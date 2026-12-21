//! A schema as a SQL dump, read through DBMS_METADATA with the
//! storage clauses turned off, so the file recreates the objects
//! rather than the segments they happen to sit in. Foreign keys,
//! plain indexes and comments are written after the rows; views and
//! routines after that; triggers last.

use tablepro_core::CallOptions;
use tablepro_core::DriverError;
use tablepro_core::dump::{
    DumpCatalog, DumpObject, DumpObjectKind, DumpScope, DumpSection, DumpSkip, DumpSkipReason, DumpStatement, DumpTable,
};
use tablepro_core::meta::TableRef;

use crate::catalog;
use crate::connection::{OracleConnection, text_params};
use crate::dialect::quote;

const OBJECTS_SQL: &str = "SELECT OBJECT_NAME, OBJECT_TYPE FROM ALL_OBJECTS \
    WHERE OWNER = :1 AND OBJECT_TYPE IN ('SEQUENCE', 'TYPE', 'TYPE BODY', 'PACKAGE', 'PACKAGE BODY', \
    'SYNONYM', 'DATABASE LINK', 'TABLE', 'VIEW', 'MATERIALIZED VIEW', 'FUNCTION', 'PROCEDURE', 'TRIGGER') \
    AND OBJECT_NAME NOT LIKE 'BIN$%' AND OBJECT_NAME NOT LIKE 'ISEQ$$%' \
    AND NOT (OBJECT_TYPE = 'TABLE' AND EXISTS (SELECT 1 FROM ALL_OBJECTS mv \
    WHERE mv.OWNER = ALL_OBJECTS.OWNER AND mv.OBJECT_NAME = ALL_OBJECTS.OBJECT_NAME \
    AND mv.OBJECT_TYPE = 'MATERIALIZED VIEW')) \
    ORDER BY OBJECT_TYPE, OBJECT_NAME";

const INDEXES_SQL: &str = "SELECT i.INDEX_NAME, i.TABLE_NAME FROM ALL_INDEXES i \
    WHERE i.TABLE_OWNER = :1 AND i.INDEX_TYPE <> 'LOB' AND i.INDEX_NAME NOT LIKE 'BIN$%' \
    AND NOT EXISTS (SELECT 1 FROM ALL_CONSTRAINTS c WHERE c.OWNER = i.OWNER \
    AND c.INDEX_NAME = i.INDEX_NAME AND c.CONSTRAINT_TYPE IN ('P', 'U')) \
    ORDER BY i.TABLE_NAME, i.INDEX_NAME";

const REFERENCES_SQL: &str = "SELECT c.TABLE_NAME, r.OWNER, r.TABLE_NAME FROM ALL_CONSTRAINTS c \
    JOIN ALL_CONSTRAINTS r ON r.OWNER = c.R_OWNER AND r.CONSTRAINT_NAME = c.R_CONSTRAINT_NAME \
    WHERE c.OWNER = :1 AND c.CONSTRAINT_TYPE = 'R'";

const FOREIGN_KEYS_SQL: &str = "SELECT c.TABLE_NAME, c.CONSTRAINT_NAME, cc.COLUMN_NAME, r.OWNER, r.TABLE_NAME, \
    rc.COLUMN_NAME, c.DELETE_RULE \
    FROM ALL_CONSTRAINTS c \
    JOIN ALL_CONS_COLUMNS cc ON cc.OWNER = c.OWNER AND cc.CONSTRAINT_NAME = c.CONSTRAINT_NAME \
    JOIN ALL_CONSTRAINTS r ON r.OWNER = c.R_OWNER AND r.CONSTRAINT_NAME = c.R_CONSTRAINT_NAME \
    JOIN ALL_CONS_COLUMNS rc ON rc.OWNER = r.OWNER AND rc.CONSTRAINT_NAME = r.CONSTRAINT_NAME \
    AND rc.POSITION = cc.POSITION \
    WHERE c.OWNER = :1 AND c.CONSTRAINT_TYPE = 'R' \
    ORDER BY c.TABLE_NAME, c.CONSTRAINT_NAME, cc.POSITION";

const TABLE_COMMENTS_SQL: &str = "SELECT TABLE_NAME, COMMENTS FROM ALL_TAB_COMMENTS \
    WHERE OWNER = :1 AND COMMENTS IS NOT NULL ORDER BY TABLE_NAME";

const COLUMN_COMMENTS_SQL: &str = "SELECT TABLE_NAME, COLUMN_NAME, COMMENTS FROM ALL_COL_COMMENTS \
    WHERE OWNER = :1 AND COMMENTS IS NOT NULL ORDER BY TABLE_NAME, COLUMN_NAME";

const SET_TRANSFORMS: &str = "BEGIN \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'STORAGE', FALSE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'TABLESPACE', FALSE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'SEGMENT_ATTRIBUTES', FALSE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'REF_CONSTRAINTS', FALSE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'SQLTERMINATOR', FALSE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'PRETTY', TRUE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'FORCE', TRUE); \
    END;";

const RESET_TRANSFORMS: &str = "BEGIN \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'STORAGE', TRUE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'TABLESPACE', TRUE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'SEGMENT_ATTRIBUTES', TRUE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'REF_CONSTRAINTS', TRUE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'PRETTY', FALSE); \
    DBMS_METADATA.SET_TRANSFORM_PARAM(DBMS_METADATA.SESSION_TRANSFORM, 'FORCE', FALSE); \
    END;";

pub(crate) async fn read_dump_catalog(
    connection: &OracleConnection,
    scope: &DumpScope,
    options: &CallOptions,
) -> Result<DumpCatalog, DriverError> {
    // A dump of the database is a dump of the connection's schema:
    // every other user in the database is another workspace's data.
    let schema = match scope {
        DumpScope::Schema(schema) => schema.clone(),
        DumpScope::Database => connection.current_schema().to_owned(),
    };
    let _ = connection.execute(SET_TRANSFORMS, &[], 0, options).await;
    let catalog = read_schema(connection, &schema, options).await;
    let _ = connection.execute(RESET_TRANSFORMS, &[], 0, options).await;
    catalog
}

async fn read_schema(
    connection: &OracleConnection,
    schema: &str,
    options: &CallOptions,
) -> Result<DumpCatalog, DriverError> {
    let rows = connection
        .query_rows(OBJECTS_SQL, &text_params(&[schema]), options)
        .await?;
    let mut catalog = DumpCatalog::default();
    let mut tables: Vec<String> = Vec::new();
    for row in &rows {
        let (Some(name), Some(object_type)) = (catalog::text_at(row, 0), catalog::text_at(row, 1)) else {
            continue;
        };
        let Some((kind, section, body)) = placement(&object_type) else {
            continue;
        };
        match get_ddl(connection, &object_type, &name, schema, options).await {
            Some(sql) => {
                if object_type == "TABLE" {
                    tables.push(name.clone());
                    catalog.objects.push(DumpObject::table(
                        TableRef::new(Some(schema.to_owned()), name.clone()),
                        vec![DumpStatement::new(sql)],
                    ));
                } else {
                    catalog.objects.push(DumpObject::new(
                        kind,
                        section,
                        Some(schema.to_owned()),
                        name,
                        vec![if body {
                            DumpStatement::body(sql)
                        } else {
                            DumpStatement::new(sql)
                        }],
                    ));
                }
            }
            None => catalog.skipped.push(DumpSkip {
                kind,
                schema: Some(schema.to_owned()),
                name,
                reason: DumpSkipReason::NoDefinition,
            }),
        }
    }
    read_indexes(connection, schema, options, &mut catalog).await;
    read_foreign_keys(connection, schema, options, &mut catalog).await;
    read_comments(connection, schema, options, &mut catalog).await;
    catalog.tables = dump_tables(connection, schema, &tables, options).await;
    catalog.objects.sort_by_key(|object| object.section);
    Ok(catalog)
}

/// Where an object kind goes in the file, and whether its text is a
/// PL/SQL body. Packages and synonyms have no kind of their own in the
/// dump model, so they ride under the closest one; the statement
/// itself is the server's.
fn placement(object_type: &str) -> Option<(DumpObjectKind, DumpSection, bool)> {
    Some(match object_type {
        "SEQUENCE" => (DumpObjectKind::Sequence, DumpSection::BeforeData, false),
        "TYPE" => (DumpObjectKind::Type, DumpSection::BeforeData, true),
        "PACKAGE" => (DumpObjectKind::Procedure, DumpSection::BeforeData, true),
        "SYNONYM" => (DumpObjectKind::View, DumpSection::BeforeData, false),
        "DATABASE LINK" => (DumpObjectKind::View, DumpSection::BeforeData, false),
        "TABLE" => (DumpObjectKind::Table, DumpSection::BeforeData, false),
        "VIEW" => (DumpObjectKind::View, DumpSection::Programs, false),
        "MATERIALIZED VIEW" => (DumpObjectKind::MaterializedView, DumpSection::Programs, false),
        "FUNCTION" => (DumpObjectKind::Function, DumpSection::Programs, true),
        "PROCEDURE" => (DumpObjectKind::Procedure, DumpSection::Programs, true),
        "PACKAGE BODY" => (DumpObjectKind::Procedure, DumpSection::Programs, true),
        "TYPE BODY" => (DumpObjectKind::Type, DumpSection::Programs, true),
        "TRIGGER" => (DumpObjectKind::Trigger, DumpSection::Triggers, true),
        _ => return None,
    })
}

async fn get_ddl(
    connection: &OracleConnection,
    object_type: &str,
    name: &str,
    schema: &str,
    options: &CallOptions,
) -> Option<String> {
    // DBMS_METADATA names a database link DB_LINK, not DATABASE_LINK.
    let metadata_type = if object_type == "DATABASE LINK" {
        "DB_LINK".to_owned()
    } else {
        object_type.replace(' ', "_")
    };
    let rows = connection
        .query_rows(
            catalog::GET_DDL_SQL,
            &text_params(&[&metadata_type, name, schema]),
            options,
        )
        .await
        .ok()?;
    rows.first()
        .and_then(|row| catalog::text_at(row, 0))
        .map(|sql| sql.trim().trim_end_matches(';').trim().to_owned())
        .filter(|sql| !sql.is_empty())
}

async fn read_indexes(connection: &OracleConnection, schema: &str, options: &CallOptions, catalog: &mut DumpCatalog) {
    let Ok(rows) = connection
        .query_rows(INDEXES_SQL, &text_params(&[schema]), options)
        .await
    else {
        return;
    };
    for row in &rows {
        let Some(name) = catalog::text_at(row, 0) else { continue };
        match get_ddl(connection, "INDEX", &name, schema, options).await {
            Some(sql) => catalog.objects.push(DumpObject::new(
                DumpObjectKind::Index,
                DumpSection::AfterData,
                Some(schema.to_owned()),
                name,
                vec![DumpStatement::new(sql)],
            )),
            None => catalog.skipped.push(DumpSkip {
                kind: DumpObjectKind::Index,
                schema: Some(schema.to_owned()),
                name,
                reason: DumpSkipReason::NoDefinition,
            }),
        }
    }
}

async fn read_foreign_keys(
    connection: &OracleConnection,
    schema: &str,
    options: &CallOptions,
    catalog: &mut DumpCatalog,
) {
    let Ok(rows) = connection
        .query_rows(FOREIGN_KEYS_SQL, &text_params(&[schema]), options)
        .await
    else {
        return;
    };
    // Group the column rows back into one ALTER per constraint.
    let mut grouped: Vec<(String, String, Vec<String>, String, String, Vec<String>, Option<String>)> = Vec::new();
    for row in &rows {
        let (Some(table), Some(name), Some(column), Some(ref_schema), Some(ref_table), Some(ref_column)) = (
            catalog::text_at(row, 0),
            catalog::text_at(row, 1),
            catalog::text_at(row, 2),
            catalog::text_at(row, 3),
            catalog::text_at(row, 4),
            catalog::text_at(row, 5),
        ) else {
            continue;
        };
        match grouped
            .iter_mut()
            .find(|(group_table, group_name, ..)| *group_table == table && *group_name == name)
        {
            Some((_, _, columns, _, _, ref_columns, _)) => {
                columns.push(column);
                ref_columns.push(ref_column);
            }
            None => grouped.push((
                table,
                name,
                vec![column],
                ref_schema,
                ref_table,
                vec![ref_column],
                catalog::text_at(row, 6),
            )),
        }
    }
    for (table, name, columns, ref_schema, ref_table, ref_columns, delete_rule) in grouped {
        let action = match delete_rule.as_deref() {
            Some("CASCADE") => " ON DELETE CASCADE",
            Some("SET NULL") => " ON DELETE SET NULL",
            _ => "",
        };
        let sql = format!(
            "ALTER TABLE {}.{} ADD CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({}){action}",
            quote(schema),
            quote(&table),
            quote(&name),
            columns
                .iter()
                .map(|column| quote(column))
                .collect::<Vec<_>>()
                .join(", "),
            quote(&ref_schema),
            quote(&ref_table),
            ref_columns
                .iter()
                .map(|column| quote(column))
                .collect::<Vec<_>>()
                .join(", "),
        );
        catalog.objects.push(DumpObject::new(
            DumpObjectKind::ForeignKey,
            DumpSection::AfterData,
            Some(schema.to_owned()),
            name,
            vec![DumpStatement::new(sql)],
        ));
    }
}

async fn read_comments(connection: &OracleConnection, schema: &str, options: &CallOptions, catalog: &mut DumpCatalog) {
    if let Ok(rows) = connection
        .query_rows(TABLE_COMMENTS_SQL, &text_params(&[schema]), options)
        .await
    {
        for row in &rows {
            let (Some(table), Some(comment)) = (catalog::text_at(row, 0), catalog::text_at(row, 1)) else {
                continue;
            };
            catalog.objects.push(DumpObject::new(
                DumpObjectKind::Comment,
                DumpSection::AfterData,
                Some(schema.to_owned()),
                table.clone(),
                vec![DumpStatement::new(format!(
                    "COMMENT ON TABLE {}.{} IS {}",
                    quote(schema),
                    quote(&table),
                    crate::dialect::quote_text(&comment)
                ))],
            ));
        }
    }
    if let Ok(rows) = connection
        .query_rows(COLUMN_COMMENTS_SQL, &text_params(&[schema]), options)
        .await
    {
        for row in &rows {
            let (Some(table), Some(column), Some(comment)) = (
                catalog::text_at(row, 0),
                catalog::text_at(row, 1),
                catalog::text_at(row, 2),
            ) else {
                continue;
            };
            catalog.objects.push(DumpObject::new(
                DumpObjectKind::Comment,
                DumpSection::AfterData,
                Some(schema.to_owned()),
                format!("{table}.{column}"),
                vec![DumpStatement::new(format!(
                    "COMMENT ON COLUMN {}.{}.{} IS {}",
                    quote(schema),
                    quote(&table),
                    quote(&column),
                    crate::dialect::quote_text(&comment)
                ))],
            ));
        }
    }
}

async fn dump_tables(
    connection: &OracleConnection,
    schema: &str,
    tables: &[String],
    options: &CallOptions,
) -> Vec<DumpTable> {
    let references = connection
        .query_rows(REFERENCES_SQL, &text_params(&[schema]), options)
        .await
        .unwrap_or_default();
    tables
        .iter()
        .map(|table| {
            let mut dump = DumpTable::new(TableRef::new(Some(schema.to_owned()), table.clone()));
            for row in &references {
                if catalog::text_at(row, 0).as_deref() != Some(table.as_str()) {
                    continue;
                }
                let (Some(ref_schema), Some(ref_table)) = (catalog::text_at(row, 1), catalog::text_at(row, 2)) else {
                    continue;
                };
                if ref_schema == schema && ref_table == *table {
                    dump.one_row_per_insert = true;
                }
                dump.references.push(TableRef::new(Some(ref_schema), ref_table));
            }
            dump
        })
        .collect()
}

/// The values a dump query binds, named once for the tests.
#[cfg(test)]
#[cfg(test)]
fn bound(schema: &str) -> Vec<tablepro_core::value::Value> {
    text_params(&[schema])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tablepro_core::value::Value;

    #[test]
    fn placement_orders_the_dump() {
        assert_eq!(
            placement("TABLE"),
            Some((DumpObjectKind::Table, DumpSection::BeforeData, false))
        );
        assert_eq!(
            placement("TRIGGER"),
            Some((DumpObjectKind::Trigger, DumpSection::Triggers, true))
        );
        assert_eq!(placement("INDEX"), None);
        assert_eq!(bound("HR"), [Value::Text("HR".to_owned())]);
    }
}
