use monarch_db::{Error, MonarchDB, StaticMonarchConfiguration};
use rusqlite::Connection;

const CREATE: &str = "CREATE TABLE notes (body TEXT);";
const ADD_AUTHOR: &str =
    "-- monarch: compatible\nALTER TABLE notes ADD COLUMN author TEXT DEFAULT 'nobody';";
const ADD_TITLE: &str = "-- monarch: compatible\nALTER TABLE notes ADD COLUMN title TEXT;";
const RENAME: &str = "ALTER TABLE notes RENAME COLUMN body TO content;";

fn named<const N: usize>(name: &'static str, migrations: [&'static str; N]) -> MonarchDB {
    StaticMonarchConfiguration {
        name,
        enable_foreign_keys: true,
        migrations,
    }
    .into()
}

fn app<const N: usize>(migrations: [&'static str; N]) -> MonarchDB {
    named("app", migrations)
}

fn is_too_new(monarch: &MonarchDB, connection: &mut Connection) -> bool {
    match monarch.migrations(connection).prepare() {
        Ok(()) => false,
        Err(Error::SchemaTooNew { .. }) => true,
        Err(error) => panic!("{error}"),
    }
}

#[test]
fn an_older_build_uses_a_compatible_database_as_it_is() -> Result<(), Error> {
    let newer = app([CREATE, ADD_AUTHOR, ADD_TITLE]);
    let older = app([CREATE]);
    let mut connection = newer.open_in_memory()?;

    // Twice, because opening it must not make it look older or less compatible.
    for _ in 0..2 {
        assert!(!is_too_new(&older, &mut connection));
        assert_eq!(older.schema_version(&connection)?, 3);
    }
    connection.execute("INSERT INTO notes (body) VALUES ('a')", [])?;

    // Rolling forward again has nothing to do.
    assert!(!is_too_new(&newer, &mut connection));
    Ok(())
}

#[test]
fn an_incompatible_migration_keeps_out_builds_from_before_it() -> Result<(), Error> {
    let mut connection = app([CREATE, ADD_AUTHOR, RENAME, ADD_TITLE]).open_in_memory()?;
    assert!(is_too_new(&app([CREATE]), &mut connection));
    assert!(is_too_new(&app([CREATE, ADD_AUTHOR]), &mut connection));
    assert!(!is_too_new(
        &app([CREATE, ADD_AUTHOR, RENAME]),
        &mut connection
    ));
    Ok(())
}

#[test]
fn a_later_incompatible_migration_withdraws_compatibility() -> Result<(), Error> {
    let mut connection = app([CREATE, ADD_AUTHOR]).open_in_memory()?;
    assert!(!is_too_new(&app([CREATE]), &mut connection));
    assert!(!is_too_new(
        &app([CREATE, ADD_AUTHOR, RENAME]),
        &mut connection
    ));
    assert!(is_too_new(&app([CREATE]), &mut connection));
    Ok(())
}

#[test]
fn a_mark_changed_later_takes_effect_when_next_opened() -> Result<(), Error> {
    const UNMARKED: &str = "ALTER TABLE notes ADD COLUMN author TEXT DEFAULT 'nobody';";
    let mut connection = app([CREATE, UNMARKED]).open_in_memory()?;
    assert!(is_too_new(&app([CREATE]), &mut connection));
    assert!(!is_too_new(&app([CREATE, ADD_AUTHOR]), &mut connection));
    assert!(!is_too_new(&app([CREATE]), &mut connection));
    assert!(!is_too_new(&app([CREATE, UNMARKED]), &mut connection));
    assert!(is_too_new(&app([CREATE]), &mut connection));
    Ok(())
}

#[test]
fn a_record_from_before_the_last_migration_is_ignored() -> Result<(), Error> {
    let mut connection = app([CREATE, ADD_AUTHOR]).open_in_memory()?;
    // As a monarch-db which doesn't know of compatibility would leave it.
    connection.execute("UPDATE monarch_db_schema_version SET version = 3", [])?;
    assert!(is_too_new(&app([CREATE]), &mut connection));
    Ok(())
}

#[test]
fn schemas_in_one_database_are_separate() -> Result<(), Error> {
    let mut connection = app([CREATE, ADD_AUTHOR]).open_in_memory()?;
    let other = named("other", ["CREATE TABLE a (id);", "CREATE TABLE b (id);"]);
    other.migrations(&mut connection).prepare()?;

    assert!(!is_too_new(&app([CREATE]), &mut connection));
    let older = named("other", ["CREATE TABLE a (id);"]);
    assert!(is_too_new(&older, &mut connection));
    Ok(())
}
