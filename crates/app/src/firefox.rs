//! Clears browsing history from a Firefox places.sqlite but keeps
//! bookmarks. Deleting the whole file would lose them.

use std::path::Path;

use rusqlite::{Connection, OpenFlags};

const STATEMENTS: [&str; 6] = [
    "DELETE FROM moz_historyvisits",
    "DELETE FROM moz_inputhistory",
    "DELETE FROM moz_places_metadata",
    "DELETE FROM moz_places_metadata_search_queries",
    "DELETE FROM moz_places WHERE id NOT IN (SELECT fk FROM moz_bookmarks WHERE fk IS NOT NULL)",
    "DELETE FROM moz_origins WHERE id NOT IN (SELECT origin_id FROM moz_places)",
];

pub fn clear_history(path: &Path) -> Result<u64, String> {
    let before = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if !before.file_type().is_file() {
        return Err("not a regular file".into());
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|e| e.to_string())?;
    // Overwrite deleted rows with zeros so they can't be read back from
    // the file.
    conn.execute_batch("PRAGMA secure_delete = ON; BEGIN IMMEDIATE;").map_err(|e| e.to_string())?;
    for sql in STATEMENTS {
        if let Err(e) = conn.execute(sql, []) {
            // Older Firefox versions lack some tables.
            if !e.to_string().contains("no such table") {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e.to_string());
            }
        }
    }
    let _ = conn.execute(
        "UPDATE moz_places SET visit_count = 0, last_visit_date = NULL, frecency = 0",
        [],
    );
    conn.execute_batch("COMMIT").map_err(|e| e.to_string())?;
    // VACUUM rewrites the file so the old pages are gone, not just marked
    // free.
    conn.execute_batch("VACUUM").map_err(|e| e.to_string())?;
    drop(conn);
    let after = std::fs::metadata(path).map(|m| m.len()).unwrap_or(before.len());
    Ok(before.len().saturating_sub(after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_bookmarks() {
        let path = std::env::temp_dir().join(format!("lc-places-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch(
                "CREATE TABLE moz_places (id INTEGER PRIMARY KEY, url TEXT, visit_count INTEGER, last_visit_date INTEGER, frecency INTEGER, origin_id INTEGER);
                 CREATE TABLE moz_historyvisits (id INTEGER PRIMARY KEY, place_id INTEGER);
                 CREATE TABLE moz_bookmarks (id INTEGER PRIMARY KEY, fk INTEGER);
                 CREATE TABLE moz_origins (id INTEGER PRIMARY KEY);
                 INSERT INTO moz_origins VALUES (1), (2);
                 INSERT INTO moz_places VALUES (1, 'https://kept.example', 3, 1, 100, 1), (2, 'https://gone.example', 5, 1, 100, 2);
                 INSERT INTO moz_historyvisits VALUES (1, 1), (2, 2);
                 INSERT INTO moz_bookmarks VALUES (1, 1);",
            )
            .unwrap();
        }
        clear_history(&path).unwrap();
        let c = Connection::open(&path).unwrap();
        let places: i64 = c.query_row("SELECT count(*) FROM moz_places", [], |r| r.get(0)).unwrap();
        let visits: i64 = c.query_row("SELECT count(*) FROM moz_historyvisits", [], |r| r.get(0)).unwrap();
        let origins: i64 = c.query_row("SELECT count(*) FROM moz_origins", [], |r| r.get(0)).unwrap();
        let url: String = c.query_row("SELECT url FROM moz_places", [], |r| r.get(0)).unwrap();
        assert_eq!((places, visits, origins), (1, 0, 1));
        assert_eq!(url, "https://kept.example");
        std::fs::remove_file(&path).unwrap();
    }
}
