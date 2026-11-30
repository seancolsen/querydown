//! Deriving the description of a database from another, with one thing in it renamed or removed.
//!
//! This is for working out what a change to the database does to code written for it: the code is
//! compiled against the schema as it was, changed to suit, and then compiled against the schema as
//! it will be.
//!
//! An edit is made to the [`PrimitiveSchema`], from which a [`Schema`](super::Schema) is built as
//! usual. A schema gives its tables and columns ids in the order they're listed, and a rename keeps
//! everything in place, so **renaming something leaves every id as it was**. Removing something
//! doesn't: the tables (or columns) listed after it get new ids.

// Nothing but the tests uses this yet: it's the groundwork for analyzing and modifying code. Remove
// this once something does.
#![allow(dead_code)]

use super::primitive_schema::{PrimitiveReference, PrimitiveSchema, PrimitiveTable};

/// A change to a schema: something in it renamed or removed.
///
/// Everything is named exactly as the schema spells it (not as code may, under flexible identifier
/// resolution). A `schema` is the names of a schema, outermost first, and is empty for the current
/// schema. An edit that names something the schema doesn't have changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SchemaEdit<'a> {
    /// Gives the schema at `schema` (which is never the current schema) the new last name `name`.
    /// So do the schemas nested within it: every table whose schema begins with `schema` follows.
    RenameSchema { schema: &'a [String], name: &'a str },
    /// Removes the schema at `schema` (which is never the current schema), with the schemas nested
    /// within it: every table whose schema begins with `schema`, and every link to or from one.
    RemoveSchema { schema: &'a [String] },
    RenameTable {
        schema: &'a [String],
        table: &'a str,
        name: &'a str,
    },
    /// Removes a table, and every link to or from it.
    RemoveTable {
        schema: &'a [String],
        table: &'a str,
    },
    RenameColumn {
        schema: &'a [String],
        table: &'a str,
        column: &'a str,
        name: &'a str,
    },
    /// Removes a column, and every link to or from it.
    RemoveColumn {
        schema: &'a [String],
        table: &'a str,
        column: &'a str,
    },
}

impl PrimitiveSchema {
    /// This schema with `edit` made to it.
    pub(crate) fn edited(&self, edit: SchemaEdit) -> PrimitiveSchema {
        let mut schema = self.clone();
        match edit {
            SchemaEdit::RenameSchema { schema: path, name } => {
                if path.is_empty() {
                    return schema;
                }
                let rename = |names: &mut Vec<String>| {
                    if names.starts_with(path) {
                        names[path.len() - 1] = name.to_owned();
                    }
                };
                for table in &mut schema.tables {
                    rename(&mut table.schema.0);
                }
                for link in &mut schema.links {
                    rename(&mut link.from.schema.0);
                    rename(&mut link.to.schema.0);
                }
            }
            SchemaEdit::RemoveSchema { schema: path } => {
                if path.is_empty() {
                    return schema;
                }
                schema.tables.retain(|t| !t.schema.0.starts_with(path));
                schema.links.retain(|link| {
                    !link.from.schema.0.starts_with(path) && !link.to.schema.0.starts_with(path)
                });
            }
            SchemaEdit::RenameTable {
                schema: path,
                table,
                name,
            } => {
                for t in &mut schema.tables {
                    if is_table(t, path, table) {
                        t.name = name.to_owned();
                    }
                }
                for link in &mut schema.links {
                    for end in [&mut link.from, &mut link.to] {
                        if refers_to_table(end, path, table) {
                            end.table = name.to_owned();
                        }
                    }
                }
            }
            SchemaEdit::RemoveTable {
                schema: path,
                table,
            } => {
                schema.tables.retain(|t| !is_table(t, path, table));
                schema.links.retain(|link| {
                    !refers_to_table(&link.from, path, table)
                        && !refers_to_table(&link.to, path, table)
                });
            }
            SchemaEdit::RenameColumn {
                schema: path,
                table,
                column,
                name,
            } => {
                for t in &mut schema.tables {
                    if is_table(t, path, table) {
                        for c in &mut t.columns {
                            if c.name == column {
                                c.name = name.to_owned();
                            }
                        }
                    }
                }
                for link in &mut schema.links {
                    for end in [&mut link.from, &mut link.to] {
                        if refers_to_table(end, path, table) && end.column == column {
                            end.column = name.to_owned();
                        }
                    }
                }
            }
            SchemaEdit::RemoveColumn {
                schema: path,
                table,
                column,
            } => {
                for t in &mut schema.tables {
                    if is_table(t, path, table) {
                        t.columns.retain(|c| c.name != column);
                    }
                }
                let refers_to_column = |end: &PrimitiveReference| {
                    refers_to_table(end, path, table) && end.column == column
                };
                schema
                    .links
                    .retain(|link| !refers_to_column(&link.from) && !refers_to_column(&link.to));
            }
        }
        schema
    }
}

fn is_table(table: &PrimitiveTable, schema: &[String], name: &str) -> bool {
    table.schema.0 == schema && table.name == name
}

fn refers_to_table(reference: &PrimitiveReference, schema: &[String], name: &str) -> bool {
    reference.schema.0 == schema && reference.table == name
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::schema::{links::Link, Schema, Table};
    use crate::tests::get_test_resource;

    fn primitive() -> PrimitiveSchema {
        serde_json::from_str(&get_test_resource("issue_schema.json")).unwrap()
    }

    fn build(primitive: PrimitiveSchema) -> Schema {
        Schema::try_from(primitive).unwrap()
    }

    fn strings(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    /// Every table's written name by its id, and every column's name by its ids.
    type Ids = (BTreeMap<usize, String>, BTreeMap<(usize, usize), String>);

    fn ids(schema: &Schema) -> Ids {
        let tables = schema
            .tables
            .values()
            .map(|table| (table.id, table.written_name()))
            .collect();
        let columns = schema
            .tables
            .values()
            .flat_map(|table| {
                table
                    .columns
                    .values()
                    .map(|column| ((table.id, column.id), column.name.clone()))
            })
            .collect();
        (tables, columns)
    }

    fn table<'a>(schema: &'a Schema, written_name: &str) -> &'a Table {
        schema
            .tables
            .values()
            .find(|table| table.written_name() == written_name)
            .unwrap_or_else(|| panic!("no table {written_name}"))
    }

    /// The links from `table`, as `column -> table.column`, sorted.
    fn forward_links(schema: &Schema, written_name: &str) -> Vec<String> {
        let table = table(schema, written_name);
        let mut links: Vec<String> = table
            .forward_links_to_one
            .values()
            .map(|link| {
                let target = &schema.tables[&link.get_end().table_id];
                format!(
                    "{} -> {}.{}",
                    schema.get_referenced_column_name(&link.get_start()),
                    target.written_name(),
                    schema.get_referenced_column_name(&link.get_end()),
                )
            })
            .collect();
        links.sort();
        links
    }

    /// The tables that have a link to `table`, sorted.
    fn referrers(schema: &Schema, written_name: &str) -> Vec<String> {
        let table = table(schema, written_name);
        let mut names: Vec<String> = table
            .reverse_links_to_many
            .keys()
            .chain(table.reverse_links_to_one.keys())
            .map(|id| schema.tables[id].written_name())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    #[test]
    fn renaming_a_column_keeps_every_id_and_updates_its_links() {
        let before = build(primitive());
        let after = build(primitive().edited(SchemaEdit::RenameColumn {
            schema: &[],
            table: "issues",
            column: "author",
            name: "creator",
        }));
        let (tables_before, mut columns_before) = ids(&before);
        let (tables_after, columns_after) = ids(&after);
        assert_eq!(tables_before, tables_after);
        let issues = table(&before, "issues");
        let author = issues.column_lookup["author"];
        columns_before.insert((issues.id, author), "creator".to_string());
        assert_eq!(columns_before, columns_after);
        assert!(forward_links(&after, "issues").contains(&"creator -> users.id".to_string()));
        assert!(!table(&after, "issues").column_lookup.contains_key("author"));
        // A column of the same name in another table is left alone.
        let after = build(primitive().edited(SchemaEdit::RenameColumn {
            schema: &[],
            table: "comments",
            column: "issue",
            name: "ticket",
        }));
        assert_eq!(forward_links(&after, "comments")[0], "ticket -> issues.id");
        assert!(table(&after, "assignments")
            .column_lookup
            .contains_key("issue"));
        assert!(forward_links(&after, "assignments").contains(&"issue -> issues.id".to_string()));
    }

    #[test]
    fn renaming_the_target_column_of_a_link_updates_the_link() {
        let after = build(primitive().edited(SchemaEdit::RenameColumn {
            schema: &[],
            table: "users",
            column: "id",
            name: "user_id",
        }));
        assert!(forward_links(&after, "issues").contains(&"author -> users.user_id".to_string()));
        assert_eq!(
            referrers(&after, "users"),
            referrers(&build(primitive()), "users")
        );
    }

    #[test]
    fn renaming_a_table_keeps_every_id_and_updates_its_links() {
        let before = build(primitive());
        let after = build(primitive().edited(SchemaEdit::RenameTable {
            schema: &[],
            table: "users",
            name: "people",
        }));
        let (mut tables_before, columns_before) = ids(&before);
        let (tables_after, columns_after) = ids(&after);
        tables_before.insert(table(&before, "users").id, "people".to_string());
        assert_eq!(tables_before, tables_after);
        assert_eq!(columns_before, columns_after);
        assert!(forward_links(&after, "issues").contains(&"author -> people.id".to_string()));
        assert_eq!(forward_links(&after, "people"), ["team -> teams.id"]);
        assert_eq!(
            referrers(&after, "people"),
            referrers(&before, "users"),
            "the links to the table follow it"
        );
        assert!(!after.namespace.tables.contains_key("users"));
    }

    #[test]
    fn renaming_a_schema_keeps_every_id_and_updates_its_links() {
        let before = build(primitive());
        let billing = strings(&["billing"]);
        let after = build(primitive().edited(SchemaEdit::RenameSchema {
            schema: &billing,
            name: "accounts",
        }));
        let (mut tables_before, columns_before) = ids(&before);
        let (tables_after, columns_after) = ids(&after);
        let invoices = table(&before, "/billing/invoices").id;
        tables_before.insert(invoices, "/accounts/invoices".to_string());
        assert_eq!(tables_before, tables_after);
        assert_eq!(columns_before, columns_after);
        assert_eq!(
            forward_links(&after, "/accounts/invoices"),
            forward_links(&before, "/billing/invoices")
        );
        assert!(referrers(&after, "clients").contains(&"/accounts/invoices".to_string()));
        assert!(!after.namespace.schemas.contains_key("billing"));
        // The current schema has no name to change.
        let unchanged = build(primitive().edited(SchemaEdit::RenameSchema {
            schema: &[],
            name: "x",
        }));
        assert_eq!(ids(&unchanged), ids(&before));
    }

    #[test]
    fn renaming_a_schema_renames_the_schemas_nested_within_it() {
        let json = r#"{
            "tables": [
                {"name": "a", "schema": ["db", "main"], "columns": [{"name": "id"}, {"name": "b"}]},
                {"name": "b", "schema": ["db", "other"], "columns": [{"name": "id"}]},
                {"name": "c", "schema": ["db2", "main"], "columns": [{"name": "id"}]},
                {"name": "d", "columns": [{"name": "id"}]}
            ],
            "links": [
                {"from": {"table": "a", "schema": ["db", "main"], "column": "b"},
                 "to": {"table": "b", "schema": ["db", "other"], "column": "id"}, "unique": false}
            ]
        }"#;
        let primitive: PrimitiveSchema = serde_json::from_str(json).unwrap();
        let db = strings(&["db"]);
        let renamed = build(primitive.edited(SchemaEdit::RenameSchema {
            schema: &db,
            name: "archive",
        }));
        let mut names: Vec<String> = renamed.tables.values().map(Table::written_name).collect();
        names.sort();
        assert_eq!(
            names,
            ["/archive/main/a", "/archive/other/b", "/db2/main/c", "d"]
        );
        assert_eq!(
            forward_links(&renamed, "/archive/main/a"),
            ["b -> /archive/other/b.id"]
        );
        // A nested schema is renamed by its whole path.
        let db_main = strings(&["db", "main"]);
        let renamed = build(primitive.edited(SchemaEdit::RenameSchema {
            schema: &db_main,
            name: "primary",
        }));
        let mut names: Vec<String> = renamed.tables.values().map(Table::written_name).collect();
        names.sort();
        assert_eq!(names, ["/db/other/b", "/db/primary/a", "/db2/main/c", "d"]);
        // Removing a schema removes the schemas nested within it, and the links between them.
        let removed = build(primitive.edited(SchemaEdit::RemoveSchema { schema: &db }));
        let mut names: Vec<String> = removed.tables.values().map(Table::written_name).collect();
        names.sort();
        assert_eq!(names, ["/db2/main/c", "d"]);
        let removed = build(primitive.edited(SchemaEdit::RemoveSchema { schema: &db_main }));
        assert!(forward_links(&removed, "/db/other/b").is_empty());
        assert!(referrers(&removed, "/db/other/b").is_empty());
    }

    #[test]
    fn removing_a_column_drops_its_links() {
        let before = build(primitive());
        let after = build(primitive().edited(SchemaEdit::RemoveColumn {
            schema: &[],
            table: "issues",
            column: "author",
        }));
        assert!(!table(&after, "issues").column_lookup.contains_key("author"));
        assert!(forward_links(&before, "issues").contains(&"author -> users.id".to_string()));
        assert!(!forward_links(&after, "issues")
            .iter()
            .any(|link| link.starts_with("author ")));
        assert!(referrers(&before, "users").contains(&"issues".to_string()));
        assert!(!referrers(&after, "users").contains(&"issues".to_string()));
        // The other links of the table stay.
        assert!(forward_links(&after, "issues").contains(&"project -> projects.id".to_string()));
        // Removing the column that links refer to drops those links too.
        let after = build(primitive().edited(SchemaEdit::RemoveColumn {
            schema: &[],
            table: "users",
            column: "id",
        }));
        assert!(referrers(&after, "users").is_empty());
        assert!(!forward_links(&after, "issues")
            .iter()
            .any(|link| link.starts_with("author ")));
    }

    #[test]
    fn removing_a_table_drops_its_links() {
        let after = build(primitive().edited(SchemaEdit::RemoveTable {
            schema: &[],
            table: "users",
        }));
        assert!(!after.namespace.tables.contains_key("users"));
        assert!(!forward_links(&after, "issues")
            .iter()
            .any(|link| link.contains("users")));
        assert!(!referrers(&after, "teams").contains(&"users".to_string()));
        // A table in another schema is removed by its schema and name.
        let billing = strings(&["billing"]);
        let after = build(primitive().edited(SchemaEdit::RemoveTable {
            schema: &billing,
            table: "invoices",
        }));
        assert!(after
            .tables
            .values()
            .all(|table| table.written_name() != "/billing/invoices"));
        assert!(!referrers(&after, "clients").contains(&"/billing/invoices".to_string()));
    }

    #[test]
    fn removing_a_schema_removes_its_tables_and_their_links() {
        let billing = strings(&["billing"]);
        let after = build(primitive().edited(SchemaEdit::RemoveSchema { schema: &billing }));
        assert!(after.tables.values().all(|table| table.schema.is_empty()));
        assert!(after.namespace.schemas.is_empty());
        assert!(!referrers(&after, "clients").contains(&"/billing/invoices".to_string()));
        // The current schema can't be removed.
        let unchanged = build(primitive().edited(SchemaEdit::RemoveSchema { schema: &[] }));
        assert_eq!(ids(&unchanged), ids(&build(primitive())));
    }

    #[test]
    fn an_edit_that_names_nothing_changes_nothing() {
        let before = ids(&build(primitive()));
        let nowhere = strings(&["nowhere"]);
        for edit in [
            SchemaEdit::RenameTable {
                schema: &[],
                table: "nope",
                name: "x",
            },
            SchemaEdit::RenameTable {
                schema: &nowhere,
                table: "issues",
                name: "x",
            },
            SchemaEdit::RemoveTable {
                schema: &[],
                table: "Issues",
            },
            SchemaEdit::RenameColumn {
                schema: &[],
                table: "issues",
                column: "nope",
                name: "x",
            },
            SchemaEdit::RemoveColumn {
                schema: &[],
                table: "issues",
                column: "Title",
            },
            SchemaEdit::RemoveSchema { schema: &nowhere },
        ] {
            assert_eq!(ids(&build(primitive().edited(edit))), before, "{edit:?}");
        }
    }
}
