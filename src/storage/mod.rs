use crate::domain::ProjectState;
use rusqlite::{Connection, OptionalExtension, params, types::Type};
use std::{path::Path, time::Duration};

pub struct Store {
    connection: Connection,
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS project_state (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                snapshot TEXT NOT NULL
            );",
        )?;
        Ok(Self { connection })
    }

    pub fn load(&self) -> rusqlite::Result<ProjectState> {
        let snapshot: Option<String> = self
            .connection
            .query_row(
                "SELECT snapshot FROM project_state WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()?;

        match snapshot {
            Some(json) => serde_json::from_str(&json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(error))
            }),
            None => Ok(ProjectState::default()),
        }
    }

    pub fn save(&self, state: &ProjectState) -> rusqlite::Result<()> {
        let snapshot = serde_json::to_string(state)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        self.connection.execute(
            "INSERT INTO project_state (id, snapshot) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET snapshot = excluded.snapshot",
            params![snapshot],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn new_store_returns_the_default_state_and_round_trips_a_unicode_path() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("project.sqlite");
        let store = Store::open(&database).unwrap();
        assert!(store.load().unwrap().workspace.is_none());
        let mut state = ProjectState {
            workspace: Some(PathBuf::from("โครงการ Luxion")),
            ..Default::default()
        };
        store.save(&state).unwrap();
        drop(store);

        let store = Store::open(&database).unwrap();
        assert_eq!(store.load().unwrap().workspace, state.workspace);

        state.workspace = None;
        store.save(&state).unwrap();
        assert!(store.load().unwrap().workspace.is_none());
    }

    #[test]
    fn invalid_snapshot_is_reported_instead_of_returning_empty_history() {
        let store = Store::open(Path::new(":memory:")).unwrap();
        store
            .connection
            .execute("INSERT INTO project_state VALUES (1, 'invalid')", [])
            .unwrap();
        assert!(matches!(
            store.load(),
            Err(rusqlite::Error::FromSqlConversionFailure(..))
        ));
    }
}
