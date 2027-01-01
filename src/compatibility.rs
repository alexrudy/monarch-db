//! Which builds of an application can use a database that a newer build migrated.

use rusqlite::{Connection, OptionalExtension as _, named_params};

const TABLE: &str = "monarch_db_compatibility";

/// What a migration says when builds from before it can go on using the database.
const MARKER: &str = "monarch: compatible";

/// Whether `migration` has the marker as one of the comments before its first statement.
fn is_marked(migration: &str) -> bool {
    migration
        .lines()
        .map(str::trim)
        .map_while(|line| {
            if line.is_empty() {
                Some(line)
            } else {
                line.strip_prefix("--")
            }
        })
        .any(|comment| comment.trim() == MARKER)
}

/// The fewest of `migrations` that a build may know and still use a database with all of them.
pub(crate) fn oldest_compatible<'m>(
    migrations: impl DoubleEndedIterator<Item = &'m str> + ExactSizeIterator,
) -> u32 {
    let total = migrations.len();
    (total - migrations.rev().take_while(|m| is_marked(m)).count()) as u32
}

/// Record the oldest version whose builds can use the schema `name`, now at `version`.
pub(crate) fn record(
    connection: &Connection,
    name: &str,
    version: u32,
    oldest: u32,
) -> rusqlite::Result<()> {
    if oldest == version {
        // Only builds which know every migration can use it, as when nothing is recorded.
        if has_table(connection)? {
            connection.execute(
                &format!("DELETE FROM {TABLE} WHERE monarch_schema = ?1"),
                [name],
            )?;
        }
        return Ok(());
    }
    // The version is kept too, because a build with a monarch-db which doesn't know of this
    // table may migrate the database and leave the row out of date.
    connection.execute(
        &format!(
            "CREATE TABLE IF NOT EXISTS {TABLE} (
                monarch_schema TEXT NOT NULL PRIMARY KEY,
                version INTEGER NOT NULL,
                oldest INTEGER NOT NULL
            )"
        ),
        [],
    )?;
    connection.execute(
        &format!(
            "INSERT INTO {TABLE} (monarch_schema, version, oldest)
             VALUES (:name, :version, :oldest)
             ON CONFLICT (monarch_schema)
             DO UPDATE SET version = excluded.version, oldest = excluded.oldest"
        ),
        named_params! { ":name": name, ":version": version, ":oldest": oldest },
    )?;
    Ok(())
}

/// The oldest version whose builds can use the schema `name`, which is at `version`.
pub(crate) fn recorded(connection: &Connection, name: &str, version: u32) -> rusqlite::Result<u32> {
    if !has_table(connection)? {
        return Ok(version);
    }
    let oldest = connection
        .query_row(
            &format!("SELECT oldest FROM {TABLE} WHERE monarch_schema = ?1 AND version = ?2"),
            (name, version),
            |row| row.get(0),
        )
        .optional()?;
    Ok(oldest.unwrap_or(version))
}

fn has_table(connection: &Connection) -> rusqlite::Result<bool> {
    connection
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1")?
        .exists([TABLE])
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARKED: &str = "-- monarch: compatible\nCREATE TABLE t (id);";
    const UNMARKED: &str = "CREATE TABLE t (id);";

    #[test]
    fn the_marker_is_a_comment_before_the_first_statement() {
        assert!(is_marked(MARKED));
        assert!(is_marked(
            "\n    -- Adds t.\n\n    --monarch: compatible  \r\n    CREATE TABLE t (id);"
        ));

        assert!(!is_marked(UNMARKED));
        assert!(!is_marked(""));
        assert!(!is_marked("-- not monarch: compatible"));
        assert!(!is_marked("-- monarch: compatible?"));
        assert!(!is_marked(
            "INSERT INTO t VALUES ('\n-- monarch: compatible\n');"
        ));
    }

    #[test]
    fn only_the_last_migrations_in_a_row_count() {
        let oldest = |migrations: &[&str]| oldest_compatible(migrations.iter().copied());
        assert_eq!(oldest(&[]), 0);
        assert_eq!(oldest(&[UNMARKED, UNMARKED]), 2);
        assert_eq!(oldest(&[UNMARKED, MARKED, MARKED]), 1);
        assert_eq!(oldest(&[UNMARKED, MARKED, UNMARKED]), 3);
        assert_eq!(oldest(&[UNMARKED, MARKED, UNMARKED, MARKED]), 3);
    }
}
