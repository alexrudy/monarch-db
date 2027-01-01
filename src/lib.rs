//! # Monarch-DB
//!
//! Monarch-DB is a lightweight SQLite database migration tool designed to run whenever the first
//! connection in an app opens. It provides a simple, reliable way to manage SQLite database
//! schema evolution in Rust applications.
//!
//! ## Quick Start
//!
//! ```rust
//! use monarch_db::{StaticMonarchConfiguration, MonarchDB, ConnectionConfiguration};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! // Define your migrations at compile time
//! let config = StaticMonarchConfiguration {
//!     name: "my_app",
//!     enable_foreign_keys: true,
//!     migrations: [
//!         // Migration 1: Create users table
//!         r#"
//!         CREATE TABLE users (
//!             id INTEGER PRIMARY KEY AUTOINCREMENT,
//!             username TEXT NOT NULL UNIQUE,
//!             email TEXT NOT NULL,
//!             created_at DATETIME DEFAULT CURRENT_TIMESTAMP
//!         );
//!         "#,
//!         // Migration 2: Create posts table
//!         r#"
//!         CREATE TABLE posts (
//!             id INTEGER PRIMARY KEY AUTOINCREMENT,
//!             user_id INTEGER NOT NULL,
//!             title TEXT NOT NULL,
//!             content TEXT,
//!             created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
//!             FOREIGN KEY (user_id) REFERENCES users(id)
//!         );
//!         "#,
//!     ],
//! };
//!
//! // Convert to MonarchDB instance
//! let monarch_db: MonarchDB = config.into();
//!
//! // Create connection configuration
//! let connection_config = ConnectionConfiguration {
//!     database: None, // Use in-memory database for this example
//! };
//!
//! // Create database connection with migrations applied
//! let connection = monarch_db.create_connection(&connection_config)?;
//!
//! // Use your database normally
//! connection.execute(
//!     "INSERT INTO users (username, email) VALUES (?, ?)",
//!     ["alice2", "alice2@example.com"],
//! )?;
//! # Ok(())
//! # }
//! ```
//!
//! ### Directory-Based Configuration
//!
//! Use directory-based configuration when you want to manage migrations as separate files:
//!
//! ```rust,no_run
//! use monarch_db::{MonarchConfiguration, MonarchDB, ConnectionConfiguration};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let config = MonarchConfiguration {
//!     name: "my_app".to_string(),
//!     enable_foreign_keys: true,
//!     migration_directory: "./migrations".into(),
//! };
//!
//! let monarch_db = MonarchDB::from_configuration(config)?;
//!
//! let connection_config = ConnectionConfiguration {
//!     database: Some("./my_app.db".into()),
//! };
//!
//! let connection = monarch_db.create_connection(&connection_config)?;
//!
//! // Database is ready with all migrations applied
//! # Ok(())
//! # }
//! ```
//!
//! ## Configuration Types
//!
//! - [`StaticMonarchConfiguration`] - For compile-time embedded migrations
//! - [`MonarchConfiguration`] - For runtime directory-based migrations
//! - [`ConnectionConfiguration`] - For specifying database file paths
//!
//! ## Core Types
//!
//! - [`MonarchDB`] - Main migration manager that applies schema changes
//! - [`Migrations`] - Helper for applying migrations to database connections
//! - [`Backup`] - Whether to copy a database before migrating it
//! - [`Error`] - Why a database could not be opened or migrated
//!
//! ## Newer Databases
//!
//! A database that has had more migrations applied than this [`MonarchDB`] knows about was
//! likely written by a newer version of the application. Migrating it fails with
//! [`Error::SchemaTooNew`] and leaves the schema untouched.
//!
//! The exception is when each migration it doesn't know about begins with the comment
//! `-- monarch: compatible`. That says builds from before the migration can go on reading and
//! writing the database, so they open it as it is:
//!
//! ```sql
//! -- monarch: compatible
//! ALTER TABLE users ADD COLUMN nickname TEXT;
//! ```
//!
//! The build that migrates the database records this in it, so the older build needs a version
//! of Monarch-DB that reads the record, but not the migrations.
//!

mod compatibility;

use std::{borrow::Cow, collections::BTreeMap, fmt, io, path::PathBuf};

use camino::Utf8PathBuf;
use rusqlite::{Connection, TransactionBehavior};

mod backup;

pub use backup::Backup;

type Migration = Cow<'static, str>;

const VERSION_TABLE: &str = "monarch_db_schema_version";

/// An error from opening or migrating a database.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// SQLite reported an error.
    Sqlite(rusqlite::Error),
    /// The database has had more migrations applied than are known, and they are not all
    /// marked as compatible.
    SchemaTooNew {
        /// The name of the database schema.
        name: String,
        /// The schema version recorded in the database.
        found: u32,
        /// The latest schema version that is known.
        supported: u32,
    },
    /// The database could not be backed up, so it was not migrated.
    Backup {
        /// The database file, or an empty path if it is not known.
        database: PathBuf,
        /// Why the backup failed.
        cause: Box<dyn std::error::Error + Send + Sync>,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sqlite(error) => error.fmt(f),
            Error::SchemaTooNew {
                name,
                found,
                supported,
            } => write!(
                f,
                "schema {name} is at version {found}, but the latest supported version is {supported}"
            ),
            Error::Backup { database, cause } => write!(
                f,
                "could not back up {} before migrating: {cause}",
                database.display()
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            // Display already shows these messages, so skip to their causes.
            Error::Sqlite(error) => error.source(),
            Error::Backup { cause, .. } => cause.source(),
            Error::SchemaTooNew { .. } => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Error::Sqlite(error)
    }
}

/// Configuration for opening a new SQLite database connection.
///
/// This struct controls how a database connection is established, including
/// whether to use a file-based database or an in-memory database.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
pub struct ConnectionConfiguration {
    /// Optional path to the database file.
    ///
    /// If `None`, an in-memory database will be used. If `Some`, the database
    /// will be persisted to the specified file path.
    #[cfg_attr(feature = "serde", serde(default))]
    pub database: Option<Utf8PathBuf>,
}

/// Configuration for MonarchDB that loads migrations from a directory at runtime.
///
/// This configuration is used when migrations are stored as separate files in a
/// directory and need to be loaded dynamically when the application starts.
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
pub struct MonarchConfiguration {
    /// The name of the database schema, used for tracking migration versions.
    pub name: String,
    /// Whether to enable foreign key constraints in SQLite.
    pub enable_foreign_keys: bool,
    /// Path to the directory containing migration files.
    pub migration_directory: Utf8PathBuf,
}

/// Configuration for MonarchDB with compile-time known migrations.
///
/// This configuration is used when all migrations are embedded in the binary
/// at compile time, typically using `include_str!` or similar macros.
/// This provides better performance and eliminates runtime file I/O.
#[derive(Debug, Clone)]
pub struct StaticMonarchConfiguration<const N: usize> {
    /// The name of the database schema, used for tracking migration versions.
    pub name: &'static str,
    /// Whether to enable foreign key constraints in SQLite.
    pub enable_foreign_keys: bool,
    /// Array of migration SQL strings, ordered from oldest to newest.
    pub migrations: [&'static str; N],
}

impl<const N: usize> From<StaticMonarchConfiguration<N>> for MonarchDB {
    fn from(configuration: StaticMonarchConfiguration<N>) -> Self {
        MonarchDB {
            name: configuration.name.into(),
            enable_foreign_keys: configuration.enable_foreign_keys,
            migrations: configuration
                .migrations
                .iter()
                .map(|q| Cow::Borrowed(*q))
                .collect(),
            backup: None,
            user_version: false,
        }
    }
}

/// MonarchDB manages schema migrations and new connections for a database.
#[derive(Debug)]
pub struct MonarchDB {
    name: Cow<'static, str>,
    enable_foreign_keys: bool,
    migrations: Vec<Migration>,
    backup: Option<Backup>,
    user_version: bool,
}

impl MonarchDB {
    /// Creates a new in-memory SQLite database connection with migrations applied.
    ///
    /// This is useful for testing or for applications that need a temporary database.
    /// All migrations will be automatically applied to the in-memory database.
    ///
    /// # Returns
    ///
    /// Returns the connection with migrations applied on success.
    ///
    /// # Errors
    ///
    /// Returns [`Error::SchemaTooNew`] if the database is newer than the known migrations,
    /// or [`Error::Sqlite`] if SQLite fails.
    pub fn open_in_memory(&self) -> Result<Connection, Error> {
        let connection = Connection::open_in_memory()?;
        self.migrate(connection)
    }

    /// Creates a new MonarchDB instance from a configuration that loads migrations from disk.
    ///
    /// This reads all migration files from the specified directory and creates a MonarchDB
    /// instance that can be used to manage database connections and schema migrations.
    ///
    /// # Arguments
    ///
    /// * `configuration` - A MonarchConfiguration containing the migration directory path,
    ///   database name, and foreign key settings.
    ///
    /// # Returns
    ///
    /// Returns a `io::Result<Self>` containing the configured MonarchDB instance.
    ///
    /// # Errors
    ///
    /// This function will return an error if:
    /// - The migration directory cannot be read
    /// - Any migration file cannot be read
    /// - File system operations fail
    pub fn from_configuration(configuration: MonarchConfiguration) -> io::Result<Self> {
        let mut migrations = BTreeMap::new();
        for diritem in configuration.migration_directory.read_dir_utf8()? {
            let entry = diritem?;

            if entry.file_type()?.is_file() {
                let query = std::fs::read_to_string(entry.path())?;
                migrations.insert(entry.file_name().to_owned(), Cow::from(query));
            }
        }

        Ok(MonarchDB {
            name: configuration.name.into(),
            enable_foreign_keys: configuration.enable_foreign_keys,
            migrations: migrations.into_values().collect(),
            backup: None,
            user_version: false,
        })
    }

    /// Backs up each database file before applying migrations to it.
    ///
    /// Without this, databases are migrated without a backup. See [`Backup`] for when a backup
    /// is made and where it goes.
    ///
    /// The backup is read through a second connection, so migrating fails if the first has
    /// exclusive access to the database, as with `PRAGMA locking_mode = EXCLUSIVE`.
    ///
    /// ```rust
    /// use monarch_db::{Backup, MonarchDB, StaticMonarchConfiguration};
    ///
    /// let monarch_db = MonarchDB::from(StaticMonarchConfiguration {
    ///     name: "my_app",
    ///     enable_foreign_keys: true,
    ///     migrations: ["CREATE TABLE users (id INTEGER PRIMARY KEY);"],
    /// })
    /// .with_backup(Backup::beside_database().keep(3));
    /// ```
    pub fn with_backup(mut self, backup: Backup) -> Self {
        self.backup = Some(backup);
        self
    }

    /// Keeps the schema version in SQLite's `user_version` too, and takes over from it.
    ///
    /// Use this to move a database whose migrations were counted in `user_version` to
    /// Monarch-DB. Its first migrations must be the ones that were counted, in the same order,
    /// and the ones already applied don't run again.
    ///
    /// `user_version` is written after each migration, so a build from before the move still
    /// reads the version it expects. A database has only one `user_version`, so no more than
    /// one schema in it can use this.
    pub fn with_user_version(mut self) -> Self {
        self.user_version = true;
        self
    }

    /// Returns the current schema version, which is the number of migrations available.
    ///
    /// This represents the latest version that the database schema can be migrated to.
    ///
    /// # Returns
    ///
    /// Returns the number of migrations as a `u32`.
    pub fn current_version(&self) -> u32 {
        self.migrations.len() as u32
    }

    /// Returns the schema version recorded in the database, without changing the database.
    ///
    /// A database that has never been migrated is at version 0.
    pub fn schema_version(&self, connection: &Connection) -> rusqlite::Result<u32> {
        let recorded = if has_version_table(connection)? {
            query_schema_version(connection, &self.name)?.unwrap_or(0)
        } else {
            0
        };
        self.or_user_version(connection, recorded)
    }

    /// The later of `recorded` and `user_version`, if that is counted too.
    fn or_user_version(&self, connection: &Connection, recorded: u32) -> rusqlite::Result<u32> {
        if !self.user_version {
            return Ok(recorded);
        }
        let counted: u32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        Ok(recorded.max(counted))
    }

    /// The fewest migrations a build may know and still use a database this one has migrated.
    fn oldest_compatible(&self) -> u32 {
        compatibility::oldest_compatible(self.migrations.iter().map(|query| query.as_ref()))
    }

    fn get_migration(&self, version: u32) -> Option<&str> {
        self.migrations
            .get(version as usize)
            .map(|query| query.as_ref())
    }

    /// Creates a new SQLite database connection with migrations applied.
    ///
    /// If a database path is specified in the configuration, opens that file.
    /// Otherwise, creates an in-memory database. All migrations will be automatically
    /// applied to ensure the schema is up to date.
    ///
    /// # Arguments
    ///
    /// * `configuration` - A ConnectionConfiguration specifying the database path.
    ///   If `database` is None, an in-memory database will be created.
    ///
    /// # Returns
    ///
    /// Returns the connection with migrations applied on success.
    ///
    /// # Errors
    ///
    /// Returns [`Error::SchemaTooNew`] if the database is newer than the known migrations,
    /// [`Error::Backup`] if a backup was asked for and failed, or [`Error::Sqlite`] if SQLite
    /// fails.
    pub fn create_connection(
        &self,
        configuration: &ConnectionConfiguration,
    ) -> Result<Connection, Error> {
        let connection = if let Some(path) = configuration.database.as_deref() {
            Connection::open(path)?
        } else {
            Connection::open_in_memory()?
        };
        self.migrate(connection)
    }

    /// Applies all necessary migrations to an existing database connection.
    ///
    /// This method takes ownership of a connection and returns it after applying
    /// all migrations to bring the schema up to the current version. It will
    /// also configure foreign key constraints if enabled.
    ///
    /// # Arguments
    ///
    /// * `connection` - An existing SQLite connection to migrate.
    ///
    /// # Returns
    ///
    /// Returns the connection with migrations applied on success.
    ///
    /// # Errors
    ///
    /// Returns [`Error::SchemaTooNew`] if the database is newer than the known migrations,
    /// [`Error::Backup`] if a backup was asked for and failed, or [`Error::Sqlite`] if SQLite
    /// fails.
    pub fn migrate(&self, mut connection: Connection) -> Result<Connection, Error> {
        let migrations = Migrations {
            connection: &mut connection,
            monarch: self,
        };
        migrations.prepare()?;
        Ok(connection)
    }

    /// Create a migration manager for the given connection.
    ///
    /// This method initializes a new `Migrations` instance, which can be used to
    /// apply migrations to the provided connection.
    pub fn migrations<'c>(&'c self, connection: &'c mut Connection) -> Migrations<'c> {
        Migrations {
            connection,
            monarch: self,
        }
    }
}

/// Helper struct for applying migrations to a database connection.
///
/// This struct manages the migration process, ensuring that the database
/// schema is brought up to the current version by applying any pending migrations.
pub struct Migrations<'c> {
    connection: &'c mut Connection,
    monarch: &'c MonarchDB,
}

impl<'c> Migrations<'c> {
    /// Prepares the database connection by configuring settings and applying migrations.
    ///
    /// This method performs the following operations:
    /// 1. Enables foreign key constraints if configured
    /// 2. Applies any pending migrations to bring the schema up to date
    ///
    /// # Returns
    ///
    /// Returns `Ok(())` on success, [`Error::SchemaTooNew`] if the database is newer than the
    /// known migrations, [`Error::Backup`] if a backup was asked for and failed, or
    /// [`Error::Sqlite`] if SQLite fails.
    #[tracing::instrument(level = "trace", skip_all, fields(monarch=%self.monarch.name))]
    pub fn prepare(self) -> Result<(), Error> {
        if self.monarch.enable_foreign_keys {
            tracing::trace!("Set foreign keys");
            self.connection.pragma_update(None, "foreign_keys", true)?;
        }
        self.migrate()?;
        Ok(())
    }

    fn migrate(self) -> Result<(), Error> {
        // A backup must see everything committed before the migration, so lock out writers first.
        let behavior = match self.monarch.backup {
            Some(_) => TransactionBehavior::Immediate,
            None => TransactionBehavior::Deferred,
        };
        let tx = self.connection.transaction_with_behavior(behavior)?;
        let recorded = select_schema_version(&tx, &self.monarch.name)?;
        let mut version = self.monarch.or_user_version(&tx, recorded)?;

        // Returning drops the transaction, which rolls it back.
        if version > self.monarch.current_version() {
            let oldest = compatibility::recorded(&tx, &self.monarch.name, version)?;
            if oldest <= self.monarch.current_version() {
                tracing::info!(
                    version,
                    known = self.monarch.current_version(),
                    "Using a database from a newer version, which is compatible"
                );
                return Ok(());
            }
            return Err(Error::SchemaTooNew {
                name: self.monarch.name.to_string(),
                found: version,
                supported: self.monarch.current_version(),
            });
        }

        if version < self.monarch.current_version()
            && let Some(backup) = &self.monarch.backup
        {
            backup.create(&tx, &self.monarch.name, version)?;
        }

        while version < self.monarch.current_version() {
            let query = self
                .monarch
                .get_migration(version)
                .expect("version <-> migration mismatch");
            tracing::trace!("Running migration to version {}", version + 1);
            tx.execute_batch(query)?;
            version += 1;
        }

        set_schema_version(&tx, &self.monarch.name, version)?;
        if self.monarch.user_version {
            tx.pragma_update(None, "user_version", version)?;
        }
        compatibility::record(
            &tx,
            &self.monarch.name,
            version,
            self.monarch.oldest_compatible(),
        )?;
        tx.commit()?;
        tracing::debug!("Migrations complete");
        Ok(())
    }
}

fn create_schema_version_table(connection: &Connection) -> rusqlite::Result<()> {
    let mut stmt = connection.prepare(include_str!("00.versions.sql"))?;
    stmt.execute([])?;
    Ok(())
}

fn insert_initial_schema_version(connection: &Connection, name: &str) -> rusqlite::Result<()> {
    let mut stmt = connection.prepare(&format!(
        "INSERT INTO {VERSION_TABLE} (monarch_schema, version) VALUES (:name, 0)"
    ))?;
    stmt.execute(&[(":name", name)])?;
    Ok(())
}

fn has_version_table(connection: &Connection) -> rusqlite::Result<bool> {
    let mut stmt = connection.prepare("SELECT name FROM sqlite_master WHERE name = :table")?;
    stmt.exists(&[(":table", VERSION_TABLE)])
}

fn query_schema_version(connection: &Connection, name: &str) -> rusqlite::Result<Option<u32>> {
    let mut stmt = connection.prepare(&format!(
        "SELECT version FROM {VERSION_TABLE} WHERE monarch_schema = :name"
    ))?;
    stmt.query_map(&[(":name", name)], |row| row.get::<_, u32>(0))?
        .next()
        .transpose()
}

fn select_schema_version(connection: &Connection, name: &str) -> rusqlite::Result<u32> {
    if !has_version_table(connection)? {
        tracing::trace!("Create schema version table {VERSION_TABLE}");
        create_schema_version_table(connection)?;
        insert_initial_schema_version(connection, name)?;
        return Ok(0);
    }

    if let Some(version) = query_schema_version(connection, name)? {
        tracing::trace!(%version, "Get schema version");
        Ok(version)
    } else {
        tracing::trace!("Insert new version for {name}");
        insert_initial_schema_version(connection, name)?;
        Ok(0)
    }
}

fn set_schema_version(connection: &Connection, name: &str, version: u32) -> rusqlite::Result<()> {
    tracing::trace!(%version, "Set schema version for {name}");
    let mut stmt = connection.prepare(&format!(
        "UPDATE {VERSION_TABLE} SET version = :version WHERE monarch_schema = :name"
    ))?;
    stmt.execute(rusqlite::named_params! { ":version": version, ":name": name})?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_static_monarch_configuration_creation() {
        let config = StaticMonarchConfiguration {
            name: "test_db",
            enable_foreign_keys: true,
            migrations: [
                "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT NOT NULL);",
                "ALTER TABLE users ADD COLUMN email TEXT;",
            ],
        };

        assert_eq!(config.name, "test_db");
        assert!(config.enable_foreign_keys);
        assert_eq!(config.migrations.len(), 2);
    }

    #[test]
    fn test_static_configuration_to_monarch_db() {
        let config = StaticMonarchConfiguration {
            name: "test_db",
            enable_foreign_keys: false,
            migrations: ["CREATE TABLE posts (id INTEGER PRIMARY KEY, title TEXT NOT NULL);"],
        };

        let monarch_db: MonarchDB = config.into();
        assert_eq!(monarch_db.current_version(), 1);
        assert_eq!(monarch_db.name, "test_db");
        assert!(!monarch_db.enable_foreign_keys);
    }

    #[test]
    fn test_open_in_memory_with_static_migrations() -> Result<(), Error> {
        let config = StaticMonarchConfiguration {
            name: "test_memory_db",
            enable_foreign_keys: true,
            migrations: [
                "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL);",
                "CREATE INDEX idx_items_name ON items(name);",
            ],
        };

        let monarch_db: MonarchDB = config.into();
        let connection = monarch_db.open_in_memory()?;

        // Verify the table was created
        let mut stmt = connection
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='items'")?;
        let table_exists: bool = stmt.query_map([], |_| Ok(true))?.next().is_some();
        assert!(table_exists);

        // Verify the index was created
        let mut stmt = connection.prepare(
            "SELECT name FROM sqlite_master WHERE type='index' AND name='idx_items_name'",
        )?;
        let index_exists: bool = stmt.query_map([], |_| Ok(true))?.next().is_some();
        assert!(index_exists);

        Ok(())
    }

    #[test]
    fn test_create_connection_with_static_migrations() -> Result<(), Error> {
        let config = StaticMonarchConfiguration {
            name: "test_file_db",
            enable_foreign_keys: false,
            migrations: [
                "CREATE TABLE products (id INTEGER PRIMARY KEY, name TEXT NOT NULL, price REAL);",
            ],
        };

        let monarch_db: MonarchDB = config.into();
        let connection_config = ConnectionConfiguration { database: None };
        let connection = monarch_db.create_connection(&connection_config)?;

        // Verify the table was created
        let mut stmt = connection
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name='products'")?;
        let table_exists: bool = stmt.query_map([], |_| Ok(true))?.next().is_some();
        assert!(table_exists);

        // Test inserting data
        connection.execute(
            "INSERT INTO products (name, price) VALUES (?, ?)",
            ["Test Product", "19.99"],
        )?;

        // Verify data was inserted
        let mut stmt = connection.prepare("SELECT COUNT(*) FROM products")?;
        let count: i64 = stmt.query_row([], |row| row.get(0))?;
        assert_eq!(count, 1);

        Ok(())
    }

    #[test]
    fn test_migration_versioning() -> Result<(), Error> {
        let config = StaticMonarchConfiguration {
            name: "versioning_test",
            enable_foreign_keys: false,
            migrations: [
                "CREATE TABLE v1_table (id INTEGER PRIMARY KEY);",
                "CREATE TABLE v2_table (id INTEGER PRIMARY KEY);",
                "CREATE TABLE v3_table (id INTEGER PRIMARY KEY);",
            ],
        };

        let monarch_db: MonarchDB = config.into();
        assert_eq!(monarch_db.current_version(), 3);

        let connection = monarch_db.open_in_memory()?;

        // Verify all tables were created
        let table_names = ["v1_table", "v2_table", "v3_table"];
        for table_name in table_names {
            let mut stmt = connection.prepare(&format!(
                "SELECT name FROM sqlite_master WHERE type='table' AND name='{table_name}'"
            ))?;
            let table_exists: bool = stmt.query_map([], |_| Ok(true))?.next().is_some();
            assert!(table_exists, "Table {table_name} should exist");
        }

        Ok(())
    }

    #[test]
    fn test_newer_database_is_rejected() -> Result<(), Error> {
        let newer: MonarchDB = StaticMonarchConfiguration {
            name: "newer_test",
            enable_foreign_keys: false,
            migrations: [
                "CREATE TABLE v1_table (id INTEGER PRIMARY KEY);",
                "CREATE TABLE v2_table (id INTEGER PRIMARY KEY);",
            ],
        }
        .into();
        let older: MonarchDB = StaticMonarchConfiguration {
            name: "newer_test",
            enable_foreign_keys: false,
            migrations: ["CREATE TABLE v1_table (id INTEGER PRIMARY KEY);"],
        }
        .into();

        let mut connection = newer.open_in_memory()?;
        let result = older.migrations(&mut connection).prepare();

        assert!(matches!(
            result,
            Err(Error::SchemaTooNew {
                found: 2,
                supported: 1,
                ..
            })
        ));
        assert_eq!(older.schema_version(&connection)?, 2);
        Ok(())
    }

    #[test]
    fn test_schema_version_does_not_write() -> Result<(), Error> {
        let monarch_db: MonarchDB = StaticMonarchConfiguration {
            name: "read_test",
            enable_foreign_keys: false,
            migrations: ["CREATE TABLE v1_table (id INTEGER PRIMARY KEY);"],
        }
        .into();
        let connection = Connection::open_in_memory()?;

        assert_eq!(monarch_db.schema_version(&connection)?, 0);
        assert!(!has_version_table(&connection)?);
        Ok(())
    }
}
