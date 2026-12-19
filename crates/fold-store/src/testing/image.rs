use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use sqlx::{AssertSqlSafe, Row, SqliteConnection};

/// Everything a database holds that an upgrade must keep: each table's columns and rows, and the names of its triggers and indexes. A row is the `quote()` text of its columns, so a blob, a real and a NULL compare exactly, and the rows are sorted, so a table that a migration made again with the same rows compares equal whatever their storage order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub tables: BTreeMap<String, TableImage>,
    /// Each trigger's SQL by its name. Only the names must survive: a migration may replace a trigger's body under its name.
    pub triggers: BTreeMap<String, String>,
    pub indexes: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableImage {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// A change an upgrade makes on purpose to what an older database held, with the reason the migration gives for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allowed {
    /// The values of this column may change or the column may go.
    Column {
        table: &'static str,
        column: &'static str,
        reason: &'static str,
    },
    /// The table may change in any way or go.
    Table {
        table: &'static str,
        reason: &'static str,
    },
    Trigger {
        name: &'static str,
        reason: &'static str,
    },
    Index {
        name: &'static str,
        reason: &'static str,
    },
}

/// Reads the image of the database on `conn`. SQLite's own tables (`sqlite_sequence` and the statistics tables) and automatic indexes are left out: SQLite keeps them itself. `_sqlx_migrations` is in, so an image shows which migrations ran and when.
pub async fn image(conn: &mut SqliteConnection) -> Image {
    let schema = sqlx::query(
        "SELECT type, name, sql FROM sqlite_schema
         WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\' AND type IN ('table', 'trigger', 'index')
         ORDER BY name",
    )
    .fetch_all(&mut *conn)
    .await
    .expect("read the schema");
    let mut image = Image {
        tables: BTreeMap::new(),
        triggers: BTreeMap::new(),
        indexes: BTreeSet::new(),
    };
    for row in schema {
        let kind: String = row.get(0);
        let name: String = row.get(1);
        match kind.as_str() {
            "table" => {
                let table = table_image(conn, &name).await;
                image.tables.insert(name, table);
            }
            "trigger" => {
                image.triggers.insert(name, row.get(2));
            }
            _ => {
                image.indexes.insert(name);
            }
        }
    }
    image
}

async fn table_image(conn: &mut SqliteConnection, table: &str) -> TableImage {
    let columns: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
            .bind(table)
            .fetch_all(&mut *conn)
            .await
            .expect("read the columns");
    let select = columns
        .iter()
        .map(|column| format!("quote({})", identifier(column)))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {select} FROM {}", identifier(table));
    let mut rows: Vec<Vec<String>> = sqlx::query(AssertSqlSafe(sql))
        .fetch_all(&mut *conn)
        .await
        .expect("read the rows")
        .iter()
        .map(|row| (0..columns.len()).map(|at| row.get(at)).collect())
        .collect();
    rows.sort();
    TableImage { columns, rows }
}

fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl Image {
    /// The number of rows of `table`, 0 for a table the image does not have.
    pub fn rows(&self, table: &str) -> usize {
        self.tables.get(table).map_or(0, |table| table.rows.len())
    }

    /// The tables that hold a row and refuse both `UPDATE` and `DELETE` with the `<table> is append-only` message, which `assert_append_only` probes.
    pub fn append_only_tables(&self) -> Vec<String> {
        self.tables
            .keys()
            .filter(|table| self.rows(table) > 0)
            .filter(|table| {
                let refuses = |statement: &str| {
                    let on = format!("BEFORE {statement} ON {table}");
                    let message = format!("'{table} is append-only'");
                    self.triggers
                        .values()
                        .any(|sql| sql.contains(&on) && sql.contains(&message))
                };
                refuses("UPDATE") && refuses("DELETE")
            })
            .cloned()
            .collect()
    }

    /// Panics unless `later` keeps everything this image holds: every table, every column, every row with the same values in those columns, and every trigger and index name. `later` may add tables, columns, rows, triggers and indexes. `allowed` names what a migration changes on purpose; anything else that differs is listed in the panic, by table, column and row.
    pub fn assert_kept_in(&self, later: &Image, allowed: &[Allowed]) {
        let problems = self.lost_in(later, allowed);
        assert!(
            problems.is_empty(),
            "the later database lost or changed what the earlier one held; a migration that does so on purpose names the change with its reason in the allowed changes:\n{}",
            problems.join("\n")
        );
    }

    fn lost_in(&self, later: &Image, allowed: &[Allowed]) -> Vec<String> {
        let mut problems = Vec::new();
        for (name, table) in &self.tables {
            if allowed
                .iter()
                .any(|change| matches!(change, Allowed::Table { table, .. } if table == name))
            {
                continue;
            }
            let Some(after) = later.tables.get(name) else {
                problems.push(format!("table {name} is gone"));
                continue;
            };
            let mut kept = Vec::new();
            for (at, column) in table.columns.iter().enumerate() {
                let may_change = allowed.iter().any(|change| {
                    matches!(change, Allowed::Column { table, column: allowed, .. } if table == name && allowed == column)
                });
                if may_change {
                    continue;
                }
                match after.columns.iter().position(|found| found == column) {
                    Some(later_at) => kept.push((at, later_at)),
                    None => problems.push(format!("column {name}.{column} is gone")),
                }
            }
            let mut remaining: BTreeMap<Vec<&str>, usize> = BTreeMap::new();
            for row in &after.rows {
                let projected = kept.iter().map(|(_, at)| row[*at].as_str()).collect();
                *remaining.entry(projected).or_default() += 1;
            }
            let mut lost = Vec::new();
            for row in &table.rows {
                let projected: Vec<&str> = kept.iter().map(|(at, _)| row[*at].as_str()).collect();
                match remaining.get_mut(&projected) {
                    Some(count) if *count > 0 => *count -= 1,
                    _ => lost.push(projected),
                }
            }
            if !lost.is_empty() {
                let mut text = format!(
                    "{name}: {} of {} rows are lost or changed",
                    lost.len(),
                    table.rows.len()
                );
                for row in lost.iter().take(5) {
                    let values = kept
                        .iter()
                        .zip(row)
                        .map(|((at, _), value)| format!("{}={value}", table.columns[*at]))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = write!(text, "\n    ({values})");
                }
                problems.push(text);
            }
        }
        for name in self.triggers.keys() {
            let may_go = allowed
                .iter()
                .any(|change| matches!(change, Allowed::Trigger { name: allowed, .. } if allowed == name));
            if !may_go && !later.triggers.contains_key(name) {
                problems.push(format!("trigger {name} is gone"));
            }
        }
        for name in &self.indexes {
            let may_go = allowed.iter().any(
                |change| matches!(change, Allowed::Index { name: allowed, .. } if allowed == name),
            );
            if !may_go && !later.indexes.contains(name) {
                problems.push(format!("index {name} is gone"));
            }
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(columns: &[&str], rows: &[&[&str]]) -> TableImage {
        TableImage {
            columns: columns.iter().map(|c| (*c).to_owned()).collect(),
            rows: rows
                .iter()
                .map(|row| row.iter().map(|v| (*v).to_owned()).collect())
                .collect(),
        }
    }

    fn of(tables: &[(&str, TableImage)], triggers: &[&str]) -> Image {
        Image {
            tables: tables
                .iter()
                .map(|(name, table)| ((*name).to_owned(), table.clone()))
                .collect(),
            triggers: triggers
                .iter()
                .map(|name| ((*name).to_owned(), String::new()))
                .collect(),
            indexes: BTreeSet::new(),
        }
    }

    #[test]
    fn added_columns_rows_and_tables_are_kept_and_a_lost_row_is_named() {
        let before = of(
            &[("t", table(&["id", "v"], &[&["1", "'a'"], &["2", "'b'"]]))],
            &["t_no_update"],
        );
        let grown = of(
            &[
                (
                    "t",
                    table(
                        &["id", "v", "w"],
                        &[
                            &["1", "'a'", "NULL"],
                            &["2", "'b'", "3"],
                            &["3", "'c'", "NULL"],
                        ],
                    ),
                ),
                ("u", table(&["id"], &[])),
            ],
            &["t_no_update", "u_no_update"],
        );
        assert!(before.lost_in(&grown, &[]).is_empty());

        let changed = of(
            &[("t", table(&["id", "v"], &[&["1", "'a'"], &["2", "'x'"]]))],
            &[],
        );
        let problems = before.lost_in(&changed, &[]);
        assert_eq!(
            problems,
            vec![
                "t: 1 of 2 rows are lost or changed\n    (id=2, v='b')".to_owned(),
                "trigger t_no_update is gone".to_owned(),
            ]
        );
        let allowed = [
            Allowed::Column {
                table: "t",
                column: "v",
                reason: "rewritten",
            },
            Allowed::Trigger {
                name: "t_no_update",
                reason: "replaced",
            },
        ];
        assert!(before.lost_in(&changed, &allowed).is_empty());
    }

    #[test]
    fn a_gone_table_or_column_is_named_unless_allowed() {
        let before = of(
            &[("t", table(&["id", "v"], &[])), ("u", table(&["id"], &[]))],
            &[],
        );
        let after = of(&[("t", table(&["id"], &[]))], &[]);
        assert_eq!(
            before.lost_in(&after, &[]),
            vec![
                "column t.v is gone".to_owned(),
                "table u is gone".to_owned()
            ]
        );
        let allowed = [
            Allowed::Column {
                table: "t",
                column: "v",
                reason: "dropped",
            },
            Allowed::Table {
                table: "u",
                reason: "dropped",
            },
        ];
        assert!(before.lost_in(&after, &allowed).is_empty());
    }

    #[test]
    fn duplicate_rows_count_each() {
        let before = of(&[("t", table(&["v"], &[&["1"], &["1"]]))], &[]);
        let after = of(&[("t", table(&["v"], &[&["1"]]))], &[]);
        assert_eq!(
            before.lost_in(&after, &[]),
            vec!["t: 1 of 2 rows are lost or changed\n    (v=1)".to_owned()]
        );
    }
}
