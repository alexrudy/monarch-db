use std::path::{Path, PathBuf};

use monarch_db::{Backup, ConnectionConfiguration, Error, MonarchDB, StaticMonarchConfiguration};
use rusqlite::Connection;
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const MIGRATIONS: [&str; 4] = [
    "CREATE TABLE notes (body TEXT);",
    "ALTER TABLE notes ADD COLUMN author TEXT;",
    "ALTER TABLE notes ADD COLUMN title TEXT;",
    "ALTER TABLE notes ADD COLUMN tag TEXT;",
];

fn monarch<const N: usize>(name: &'static str, migrations: [&'static str; N]) -> MonarchDB {
    StaticMonarchConfiguration {
        name,
        enable_foreign_keys: true,
        migrations,
    }
    .into()
}

/// The first `N` migrations of an application.
fn app<const N: usize>() -> MonarchDB {
    monarch::<N>("app", std::array::from_fn(|index| MIGRATIONS[index]))
}

fn open(monarch: &MonarchDB, path: &Path) -> Result<Connection, Error> {
    monarch.create_connection(&ConnectionConfiguration {
        database: Some(path.to_owned().try_into().unwrap()),
    })
}

fn files(directory: &TempDir) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn columns(connection: &Connection) -> rusqlite::Result<u32> {
    connection.query_row("SELECT count(*) FROM pragma_table_info('notes')", [], |r| {
        r.get(0)
    })
}

fn setup() -> (TempDir, PathBuf) {
    let directory = TempDir::new().unwrap();
    let path = directory.path().join("app.db");
    (directory, path)
}

#[test]
fn backs_up_committed_data_before_migrating() -> TestResult {
    for mode in ["delete", "wal"] {
        let (directory, path) = setup();
        let writer = open(&app::<1>(), &path)?;
        writer.pragma_update(None, "journal_mode", mode)?;
        writer.execute("INSERT INTO notes VALUES ('kept')", [])?;

        // The writer stays open, so in WAL mode the row is not yet in the main file.
        let migrated = open(&app::<2>().with_backup(Backup::beside_database()), &path)?;
        assert_eq!(columns(&migrated)?, 2);

        let backup = Connection::open(directory.path().join("app.db.app.v1.bak"))?;
        assert_eq!(columns(&backup)?, 1);
        assert_eq!(app::<1>().schema_version(&backup)?, 1);
        let body: String = backup.query_row("SELECT body FROM notes", [], |r| r.get(0))?;
        assert_eq!(body, "kept");
        assert!(!files(&directory).iter().any(|f| f.contains("partial")));
    }
    Ok(())
}

#[test]
fn makes_no_backup_without_something_to_lose() -> TestResult {
    let (directory, path) = setup();
    let monarch = app::<1>().with_backup(Backup::beside_database());

    monarch.open_in_memory()?;
    drop(open(&monarch, &path)?); // New.
    drop(open(&monarch, &path)?); // Up to date.

    assert_eq!(files(&directory), ["app.db"]);
    Ok(())
}

#[test]
fn makes_no_backup_unless_asked() -> TestResult {
    let (directory, path) = setup();
    drop(open(&app::<1>(), &path)?);
    drop(open(&app::<2>(), &path)?);
    assert_eq!(files(&directory), ["app.db"]);
    Ok(())
}

#[test]
fn makes_no_backup_of_a_newer_database() -> TestResult {
    let (directory, path) = setup();
    drop(open(&app::<2>(), &path)?);
    let result = open(&app::<1>().with_backup(Backup::beside_database()), &path);
    assert!(matches!(result, Err(Error::SchemaTooNew { .. })));
    assert_eq!(files(&directory), ["app.db"]);
    Ok(())
}

#[test]
fn backs_up_when_a_schema_joins_an_existing_database() -> TestResult {
    let (directory, path) = setup();
    drop(open(&app::<1>(), &path)?);
    let other = monarch("team/other", ["CREATE TABLE other (id INTEGER);"]);
    drop(open(&other.with_backup(Backup::beside_database()), &path)?);
    assert_eq!(files(&directory), ["app.db", "app.db.team%2Fother.v0.bak"]);
    Ok(())
}

#[test]
fn does_not_migrate_if_the_backup_fails() -> TestResult {
    let (directory, path) = setup();
    drop(open(&app::<1>(), &path)?);
    // A file can't be renamed over a directory.
    std::fs::create_dir(directory.path().join("app.db.app.v1.bak"))?;

    let result = open(&app::<2>().with_backup(Backup::beside_database()), &path);

    assert!(matches!(result, Err(Error::Backup { .. })));
    assert_eq!(app::<1>().schema_version(&Connection::open(&path)?)?, 1);
    assert_eq!(files(&directory), ["app.db", "app.db.app.v1.bak"]);
    Ok(())
}

#[test]
fn replaces_what_an_interrupted_backup_left() -> TestResult {
    let (directory, path) = setup();
    drop(open(&app::<1>(), &path)?);
    std::fs::write(directory.path().join("app.db.app.v1.partial"), "junk")?;
    drop(open(
        &app::<2>().with_backup(Backup::beside_database()),
        &path,
    )?);
    assert_eq!(files(&directory), ["app.db", "app.db.app.v1.bak"]);
    Ok(())
}

#[test]
fn keeps_the_most_recent_backups_of_the_same_schema() -> TestResult {
    let (directory, path) = setup();
    let keep = || Backup::beside_database().keep(2);
    drop(open(&app::<1>(), &path)?);
    std::fs::write(directory.path().join("app.db.other.v1.bak"), "")?;
    drop(open(&app::<2>().with_backup(keep()), &path)?);
    drop(open(&app::<3>().with_backup(keep()), &path)?);
    drop(open(&app::<4>().with_backup(keep()), &path)?);
    assert_eq!(
        files(&directory),
        [
            "app.db",
            "app.db.app.v2.bak",
            "app.db.app.v3.bak",
            "app.db.other.v1.bak"
        ]
    );
    Ok(())
}

#[test]
fn a_new_backup_at_an_earlier_version_is_kept() -> TestResult {
    let (directory, path) = setup();
    drop(open(&app::<1>(), &path)?);
    std::fs::write(directory.path().join("app.db.app.v3.bak"), "")?;
    drop(open(
        &app::<2>().with_backup(Backup::beside_database().keep(0)),
        &path,
    )?);
    assert_eq!(files(&directory), ["app.db", "app.db.app.v1.bak"]);
    Ok(())
}

#[cfg(unix)]
#[test]
fn backups_have_the_permissions_of_the_database() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    for mode in [0o600, 0o640] {
        let (directory, path) = setup();
        drop(open(&app::<1>(), &path)?);
        std::fs::set_permissions(&path, PermissionsExt::from_mode(mode))?;
        drop(open(
            &app::<2>().with_backup(Backup::beside_database()),
            &path,
        )?);
        let backup = std::fs::metadata(directory.path().join("app.db.app.v1.bak"))?;
        assert_eq!(backup.permissions().mode() & 0o777, mode);
    }
    Ok(())
}
