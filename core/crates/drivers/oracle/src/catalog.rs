//! Catalogue reads against the ALL_* views, and the rows they return
//! read into core types. Every value travels as a `:1` bind; a bind
//! number is never reused in one statement, because the client binds
//! by position.

use tablepro_core::column::{ColumnDefault, ColumnInfo, SqlExpression};
use tablepro_core::ddl::{
    ColumnAttributes, ColumnDefinition, GeneratedColumn, GeneratedStorage, IdentityStyle, InboundForeignKey,
    ReferentialAction,
};
use tablepro_core::meta::{
    IndexInfo, IndexKey, ObjectInfo, ObjectKind, RowCountEstimate, SchemaInfo, TableEstimate, TableInfo, TableRef,
};
use tablepro_core::value::Value;
use tablepro_core::{ForeignKeyInfo, export::value_to_text};

use crate::ddl::is_system_schema;
use crate::dialect::quote;
use crate::types::CatalogTypeParts;

pub(crate) const SCHEMAS_SQL: &str = "SELECT USERNAME FROM ALL_USERS ORDER BY USERNAME";

pub(crate) fn map_schemas(rows: Vec<Vec<Value>>, current_schema: &str) -> Vec<SchemaInfo> {
    rows.iter()
        .filter_map(|row| text_at(row, 0))
        .map(|name| SchemaInfo {
            is_default: name == current_schema,
            is_system: is_system_schema(&name),
            name,
        })
        .collect()
}

/// Objects of one schema, or of every schema the login can see. A
/// materialized view's container table shares its name, so the table
/// row is left out where the view row stands for both.
pub(crate) fn objects_query(schema: Option<&str>) -> (String, Vec<Value>) {
    // A public database link belongs to no schema the tree lists, so a
    // scoped read carries it beside the schema's own objects; public
    // synonyms stay out, as a fresh database holds over a thousand of
    // them for the dictionary alone.
    let filter = if schema.is_some() {
        "AND (o.OWNER = :1 OR (o.OWNER = 'PUBLIC' AND o.OBJECT_TYPE = 'DATABASE LINK')) "
    } else {
        ""
    };
    let sql = format!(
        "SELECT o.OWNER, o.OBJECT_NAME, o.OBJECT_TYPE, t.PARTITIONED, tr.TABLE_NAME \
         FROM ALL_OBJECTS o \
         LEFT JOIN ALL_TABLES t ON t.OWNER = o.OWNER AND t.TABLE_NAME = o.OBJECT_NAME \
         AND o.OBJECT_TYPE = 'TABLE' \
         LEFT JOIN ALL_TRIGGERS tr ON tr.OWNER = o.OWNER AND tr.TRIGGER_NAME = o.OBJECT_NAME \
         AND o.OBJECT_TYPE = 'TRIGGER' \
         WHERE o.OBJECT_TYPE IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW', 'SEQUENCE', \
         'FUNCTION', 'PROCEDURE', 'TRIGGER', 'PACKAGE', 'PACKAGE BODY', 'TYPE', \
         'TYPE BODY', 'SYNONYM', 'DATABASE LINK') \
         AND o.OBJECT_NAME NOT LIKE 'BIN$%' \
         AND NOT (o.OBJECT_TYPE = 'TABLE' AND EXISTS (SELECT 1 FROM ALL_OBJECTS mv \
         WHERE mv.OWNER = o.OWNER AND mv.OBJECT_NAME = o.OBJECT_NAME \
         AND mv.OBJECT_TYPE = 'MATERIALIZED VIEW')) \
         {filter}ORDER BY o.OWNER, o.OBJECT_NAME, o.OBJECT_TYPE"
    );
    let params = schema
        .map(|schema| vec![Value::Text(schema.to_owned())])
        .unwrap_or_default();
    (sql, params)
}

pub(crate) fn map_objects(rows: Vec<Vec<Value>>) -> Vec<ObjectInfo> {
    rows.iter()
        .filter_map(|row| {
            let schema = text_at(row, 0)?;
            let name = text_at(row, 1)?;
            let kind = match text_at(row, 2)?.as_str() {
                "TABLE" if text_at(row, 3).as_deref() == Some("YES") => ObjectKind::PartitionedTable,
                "TABLE" => ObjectKind::Table,
                "VIEW" => ObjectKind::View,
                "MATERIALIZED VIEW" => ObjectKind::MaterializedView,
                "SEQUENCE" => ObjectKind::Sequence,
                "FUNCTION" => ObjectKind::Function,
                "PROCEDURE" => ObjectKind::Procedure,
                "PACKAGE" => ObjectKind::Package,
                "PACKAGE BODY" => ObjectKind::PackageBody,
                "TYPE" => ObjectKind::Type,
                "TYPE BODY" => ObjectKind::TypeBody,
                "SYNONYM" => ObjectKind::Synonym,
                "DATABASE LINK" => ObjectKind::DbLink,
                "TRIGGER" => {
                    return Some(match text_at(row, 4) {
                        Some(table) => ObjectInfo::trigger(Some(schema), name, table),
                        None => ObjectInfo::new(Some(schema), name, ObjectKind::Trigger),
                    });
                }
                _ => return None,
            };
            Some(ObjectInfo::new(Some(schema), name, kind))
        })
        .collect()
}

/// The routines a schema's packages declare. ALL_PROCEDURES names each
/// subprogram; a return argument in ALL_ARGUMENTS is what tells a
/// function from a procedure. Overloads share one row per name, as the
/// tree names a routine once.
pub(crate) const PACKAGE_ROUTINES_SQL: &str = "SELECT p.OWNER, p.OBJECT_NAME, p.PROCEDURE_NAME, \
    MAX(CASE WHEN a.ARGUMENT_NAME IS NULL AND a.POSITION = 0 THEN 1 ELSE 0 END) \
    FROM ALL_PROCEDURES p \
    LEFT JOIN ALL_ARGUMENTS a ON a.OWNER = p.OWNER AND a.PACKAGE_NAME = p.OBJECT_NAME \
    AND a.OBJECT_NAME = p.PROCEDURE_NAME AND a.SUBPROGRAM_ID = p.SUBPROGRAM_ID \
    WHERE p.OWNER = :1 AND p.OBJECT_TYPE = 'PACKAGE' AND p.PROCEDURE_NAME IS NOT NULL \
    GROUP BY p.OWNER, p.OBJECT_NAME, p.PROCEDURE_NAME \
    ORDER BY p.OBJECT_NAME, p.PROCEDURE_NAME";

/// The types a schema's packages declare: object, collection and alias
/// (subtype) types alike, as ALL_PLSQL_TYPES lists them.
pub(crate) const PACKAGE_TYPES_SQL: &str = "SELECT OWNER, PACKAGE_NAME, TYPE_NAME \
    FROM ALL_PLSQL_TYPES WHERE OWNER = :1 AND PACKAGE_NAME IS NOT NULL \
    ORDER BY PACKAGE_NAME, TYPE_NAME";

pub(crate) fn map_package_routines(rows: Vec<Vec<Value>>) -> Vec<ObjectInfo> {
    rows.iter()
        .filter_map(|row| {
            let schema = text_at(row, 0)?;
            let package = text_at(row, 1)?;
            let name = text_at(row, 2)?;
            let kind = if i64_at(row, 3) == Some(1) {
                ObjectKind::Function
            } else {
                ObjectKind::Procedure
            };
            Some(ObjectInfo::member(Some(schema), name, kind, package))
        })
        .collect()
}

pub(crate) fn map_package_types(rows: Vec<Vec<Value>>) -> Vec<ObjectInfo> {
    rows.iter()
        .filter_map(|row| {
            Some(ObjectInfo::member(
                Some(text_at(row, 0)?),
                text_at(row, 2)?,
                ObjectKind::Type,
                text_at(row, 1)?,
            ))
        })
        .collect()
}

pub(crate) const COLUMNS_SQL: &str = "SELECT c.COLUMN_NAME, c.DATA_TYPE, c.DATA_TYPE_OWNER, c.DATA_LENGTH, \
    c.CHAR_LENGTH, c.CHAR_USED, c.DATA_PRECISION, c.DATA_SCALE, c.NULLABLE, c.DATA_DEFAULT, \
    c.IDENTITY_COLUMN, c.VIRTUAL_COLUMN, cc.COMMENTS, id.GENERATION_TYPE \
    FROM ALL_TAB_COLUMNS c \
    LEFT JOIN ALL_COL_COMMENTS cc ON cc.OWNER = c.OWNER AND cc.TABLE_NAME = c.TABLE_NAME \
    AND cc.COLUMN_NAME = c.COLUMN_NAME \
    LEFT JOIN ALL_TAB_IDENTITY_COLS id ON id.OWNER = c.OWNER AND id.TABLE_NAME = c.TABLE_NAME \
    AND id.COLUMN_NAME = c.COLUMN_NAME \
    WHERE c.OWNER = :1 AND c.TABLE_NAME = :2 AND c.HIDDEN_COLUMN = 'NO' \
    ORDER BY c.COLUMN_ID";

pub(crate) const PRIMARY_KEY_SQL: &str = "SELECT c.CONSTRAINT_NAME, cc.COLUMN_NAME \
    FROM ALL_CONSTRAINTS c \
    JOIN ALL_CONS_COLUMNS cc ON cc.OWNER = c.OWNER AND cc.CONSTRAINT_NAME = c.CONSTRAINT_NAME \
    WHERE c.OWNER = :1 AND c.TABLE_NAME = :2 AND c.CONSTRAINT_TYPE = 'P' \
    ORDER BY cc.POSITION";

pub(crate) fn map_columns(rows: Vec<Vec<Value>>, primary_key: &[String]) -> Vec<ColumnDefinition> {
    rows.iter()
        .filter_map(|row| {
            let name = text_at(row, 0)?;
            let parts = CatalogTypeParts {
                data_type: text_at(row, 1)?,
                data_type_owner: text_at(row, 2),
                data_length: i64_at(row, 3),
                char_length: i64_at(row, 4),
                char_used: text_at(row, 5),
                data_precision: i64_at(row, 6),
                data_scale: i64_at(row, 7),
            };
            let identity = text_at(row, 10).as_deref() == Some("YES");
            let virtual_column = text_at(row, 11).as_deref() == Some("YES");
            let default_text = text_at(row, 9)
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty());
            let mut attributes = ColumnAttributes::default();
            if identity {
                attributes.identity = match text_at(row, 13).as_deref() {
                    Some("ALWAYS") => IdentityStyle::GeneratedAlways,
                    _ => IdentityStyle::GeneratedByDefault,
                };
            }
            if virtual_column {
                if let Some(expression) = &default_text {
                    attributes.generated = Some(GeneratedColumn {
                        expression: SqlExpression::from_catalog_text(expression.clone()),
                        storage: GeneratedStorage::Virtual,
                    });
                }
            }
            let default = match (&default_text, identity, virtual_column) {
                (Some(text), false, false) => ColumnDefault::Expression(SqlExpression::from_catalog_text(text.clone())),
                _ => ColumnDefault::None,
            };
            Some(ColumnDefinition::new(
                ColumnInfo {
                    primary_key: primary_key.contains(&name),
                    name,
                    column_type: parts.column_type(),
                    nullable: text_at(row, 8).as_deref() != Some("N"),
                    is_auto_increment: identity,
                    is_generated: virtual_column,
                    partition_scoped: false,
                    default,
                    comment: text_at(row, 12).filter(|text| !text.trim().is_empty()),
                },
                attributes,
            ))
        })
        .collect()
}

pub(crate) const INDEXES_SQL: &str = "SELECT i.INDEX_NAME, i.UNIQUENESS, i.INDEX_TYPE, ic.COLUMN_NAME, \
    ic.DESCEND, ie.COLUMN_EXPRESSION, c.CONSTRAINT_TYPE \
    FROM ALL_INDEXES i \
    JOIN ALL_IND_COLUMNS ic ON ic.INDEX_OWNER = i.OWNER AND ic.INDEX_NAME = i.INDEX_NAME \
    LEFT JOIN ALL_IND_EXPRESSIONS ie ON ie.INDEX_OWNER = ic.INDEX_OWNER \
    AND ie.INDEX_NAME = ic.INDEX_NAME AND ie.COLUMN_POSITION = ic.COLUMN_POSITION \
    LEFT JOIN ALL_CONSTRAINTS c ON c.OWNER = i.OWNER AND c.INDEX_NAME = i.INDEX_NAME \
    AND c.CONSTRAINT_TYPE IN ('P', 'U') \
    WHERE i.TABLE_OWNER = :1 AND i.TABLE_NAME = :2 AND i.INDEX_TYPE <> 'LOB' \
    AND i.INDEX_NAME NOT LIKE 'BIN$%' \
    ORDER BY i.INDEX_NAME, ic.COLUMN_POSITION";

/// An index and whether a constraint owns it, which the structure tab
/// needs before it offers to drop one.
pub(crate) struct CatalogIndex {
    pub info: IndexInfo,
    pub constraint_owned: bool,
}

pub(crate) fn map_indexes(rows: Vec<Vec<Value>>) -> Vec<CatalogIndex> {
    let mut indexes: Vec<CatalogIndex> = Vec::new();
    for row in &rows {
        let Some(name) = text_at(row, 0) else { continue };
        let descending = text_at(row, 4).as_deref() == Some("DESC");
        let key = match text_at(row, 5)
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
        {
            Some(sql) => IndexKey::Expression { sql, descending },
            None => match text_at(row, 3) {
                Some(column) => IndexKey::Column {
                    name: column,
                    descending,
                },
                None => continue,
            },
        };
        let constraint = text_at(row, 6);
        match indexes.iter_mut().find(|index| index.info.name == name) {
            Some(index) => index.info.keys.push(key),
            None => indexes.push(CatalogIndex {
                info: IndexInfo {
                    name,
                    keys: vec![key],
                    unique: text_at(row, 1).as_deref() == Some("UNIQUE") || constraint.is_some(),
                    primary: constraint.as_deref() == Some("P"),
                    predicate: None,
                    definition: None,
                },
                constraint_owned: constraint.is_some(),
            }),
        }
    }
    indexes
}

pub(crate) const INDEX_DDL_SQL: &str = "SELECT INDEX_NAME, DBMS_METADATA.GET_DDL('INDEX', INDEX_NAME, OWNER) \
    FROM ALL_INDEXES WHERE TABLE_OWNER = :1 AND TABLE_NAME = :2 AND INDEX_TYPE <> 'LOB'";

pub(crate) const FOREIGN_KEYS_SQL: &str = "SELECT c.CONSTRAINT_NAME, cc.COLUMN_NAME, r.OWNER, r.TABLE_NAME, \
    rc.COLUMN_NAME, c.DELETE_RULE \
    FROM ALL_CONSTRAINTS c \
    JOIN ALL_CONS_COLUMNS cc ON cc.OWNER = c.OWNER AND cc.CONSTRAINT_NAME = c.CONSTRAINT_NAME \
    JOIN ALL_CONSTRAINTS r ON r.OWNER = c.R_OWNER AND r.CONSTRAINT_NAME = c.R_CONSTRAINT_NAME \
    JOIN ALL_CONS_COLUMNS rc ON rc.OWNER = r.OWNER AND rc.CONSTRAINT_NAME = r.CONSTRAINT_NAME \
    AND rc.POSITION = cc.POSITION \
    WHERE c.OWNER = :1 AND c.TABLE_NAME = :2 AND c.CONSTRAINT_TYPE = 'R' \
    ORDER BY c.CONSTRAINT_NAME, cc.POSITION";

pub(crate) fn map_foreign_keys(rows: Vec<Vec<Value>>) -> Vec<ForeignKeyInfo> {
    let mut keys: Vec<ForeignKeyInfo> = Vec::new();
    for row in &rows {
        let (Some(name), Some(column), Some(ref_table), Some(ref_column)) =
            (text_at(row, 0), text_at(row, 1), text_at(row, 3), text_at(row, 4))
        else {
            continue;
        };
        match keys.iter_mut().find(|key| key.name == name) {
            Some(key) => {
                key.columns.push(column);
                key.ref_columns.push(ref_column);
            }
            None => keys.push(ForeignKeyInfo {
                name,
                columns: vec![column],
                ref_schema: text_at(row, 2),
                ref_table,
                ref_columns: vec![ref_column],
                on_delete: referential_action(text_at(row, 5).as_deref()),
                // Oracle foreign keys have no ON UPDATE action.
                on_update: None,
            }),
        }
    }
    keys
}

pub(crate) const INBOUND_FOREIGN_KEYS_SQL: &str = "SELECT c.CONSTRAINT_NAME, c.OWNER, c.TABLE_NAME, \
    cc.COLUMN_NAME, rc.COLUMN_NAME \
    FROM ALL_CONSTRAINTS c \
    JOIN ALL_CONS_COLUMNS cc ON cc.OWNER = c.OWNER AND cc.CONSTRAINT_NAME = c.CONSTRAINT_NAME \
    JOIN ALL_CONSTRAINTS r ON r.OWNER = c.R_OWNER AND r.CONSTRAINT_NAME = c.R_CONSTRAINT_NAME \
    JOIN ALL_CONS_COLUMNS rc ON rc.OWNER = r.OWNER AND rc.CONSTRAINT_NAME = r.CONSTRAINT_NAME \
    AND rc.POSITION = cc.POSITION \
    WHERE r.OWNER = :1 AND r.TABLE_NAME = :2 AND c.CONSTRAINT_TYPE = 'R' \
    ORDER BY c.OWNER, c.TABLE_NAME, c.CONSTRAINT_NAME, cc.POSITION";

pub(crate) fn map_inbound_foreign_keys(rows: Vec<Vec<Value>>) -> Vec<InboundForeignKey> {
    let mut keys: Vec<InboundForeignKey> = Vec::new();
    for row in &rows {
        let (Some(name), Some(schema), Some(table), Some(column), Some(referenced)) = (
            text_at(row, 0),
            text_at(row, 1),
            text_at(row, 2),
            text_at(row, 3),
            text_at(row, 4),
        ) else {
            continue;
        };
        let child = TableRef::new(Some(schema), table);
        match keys.iter_mut().find(|key| key.name == name && key.table == child) {
            Some(key) => {
                key.columns.push(column);
                key.referenced_columns.push(referenced);
            }
            None => keys.push(InboundForeignKey {
                name,
                table: child,
                columns: vec![column],
                referenced_columns: vec![referenced],
                child_compares_alike: true,
            }),
        }
    }
    keys
}

pub(crate) fn referential_action(text: Option<&str>) -> Option<ReferentialAction> {
    match text {
        Some("CASCADE") => Some(ReferentialAction::Cascade),
        Some("SET NULL") => Some(ReferentialAction::SetNull),
        Some("NO ACTION") => Some(ReferentialAction::NoAction),
        _ => None,
    }
}

pub(crate) const ESTIMATE_SQL: &str = "SELECT t.NUM_ROWS, t.BLOCKS, \
    (SELECT SUM(p.NUM_ROWS) FROM ALL_TAB_PARTITIONS p \
    WHERE p.TABLE_OWNER = t.OWNER AND p.TABLE_NAME = t.TABLE_NAME) \
    FROM ALL_TABLES t WHERE t.OWNER = :1 AND t.TABLE_NAME = :2";

pub(crate) fn map_estimate(rows: Vec<Vec<Value>>) -> TableEstimate {
    let Some(row) = rows.first() else {
        return TableEstimate {
            rows: RowCountEstimate::Unknown,
            heap_blocks: None,
        };
    };
    let counted = i64_at(row, 2).or_else(|| i64_at(row, 0));
    TableEstimate {
        rows: counted
            .and_then(|rows| u64::try_from(rows).ok())
            .map_or(RowCountEstimate::Unknown, RowCountEstimate::Approximate),
        heap_blocks: i64_at(row, 1).and_then(|blocks| u64::try_from(blocks).ok()),
    }
}

/// Comment and segment sizes. Binds repeat by value, never by number.
pub(crate) const TABLE_INFO_SQL: &str = "SELECT \
    (SELECT COMMENTS FROM ALL_TAB_COMMENTS WHERE OWNER = :1 AND TABLE_NAME = :2), \
    (SELECT SUM(BYTES) FROM ALL_SEGMENTS WHERE OWNER = :3 AND SEGMENT_NAME = :4 \
    AND SEGMENT_TYPE IN ('TABLE', 'TABLE PARTITION', 'TABLE SUBPARTITION', 'CLUSTER')), \
    (SELECT SUM(s.BYTES) FROM ALL_SEGMENTS s JOIN ALL_INDEXES i \
    ON i.OWNER = s.OWNER AND i.INDEX_NAME = s.SEGMENT_NAME \
    WHERE i.TABLE_OWNER = :5 AND i.TABLE_NAME = :6), \
    (SELECT SUM(BYTES) FROM ALL_SEGMENTS WHERE OWNER = :7 \
    AND SEGMENT_NAME IN (SELECT SEGMENT_NAME FROM ALL_LOBS WHERE OWNER = :8 AND TABLE_NAME = :9)) \
    FROM DUAL";

pub(crate) fn table_info_params(schema: &str, table: &str) -> Vec<Value> {
    let schema = || Value::Text(schema.to_owned());
    let table = || Value::Text(table.to_owned());
    vec![
        schema(),
        table(),
        schema(),
        table(),
        schema(),
        table(),
        schema(),
        schema(),
        table(),
    ]
}

pub(crate) fn map_table_info(rows: Vec<Vec<Value>>) -> TableInfo {
    let Some(row) = rows.first() else {
        return TableInfo::default();
    };
    let bytes = |index: usize| i64_at(row, index).and_then(|bytes| u64::try_from(bytes).ok());
    let data = bytes(1);
    let index = bytes(2);
    let lob = bytes(3);
    let total = [data, index, lob].into_iter().flatten().reduce(|sum, part| sum + part);
    TableInfo {
        comment: None,
        data_bytes: data.map(|bytes| bytes + lob.unwrap_or(0)),
        index_bytes: index,
        total_bytes: total,
    }
    .with_comment(text_at(row, 0))
}

pub(crate) const OBJECT_TYPE_SQL: &str = "SELECT OBJECT_TYPE FROM ALL_OBJECTS \
    WHERE OWNER = :1 AND OBJECT_NAME = :2 \
    AND OBJECT_TYPE IN ('TABLE', 'VIEW', 'MATERIALIZED VIEW', 'SEQUENCE', 'FUNCTION', 'PROCEDURE', 'TRIGGER') \
    ORDER BY CASE OBJECT_TYPE WHEN 'MATERIALIZED VIEW' THEN 0 ELSE 1 END \
    FETCH FIRST 1 ROW ONLY";

pub(crate) const EXTERNAL_TABLE_SQL: &str =
    "SELECT COUNT(*) FROM ALL_EXTERNAL_TABLES WHERE OWNER = :1 AND TABLE_NAME = :2";

pub(crate) const GET_DDL_SQL: &str = "SELECT DBMS_METADATA.GET_DDL(:1, :2, :3) FROM DUAL";

pub(crate) const SOURCE_SQL: &str = "SELECT TEXT FROM ALL_SOURCE \
    WHERE OWNER = :1 AND TYPE = :2 AND NAME = :3 ORDER BY LINE";

pub(crate) const VIEW_TEXT_SQL: &str = "SELECT TEXT FROM ALL_VIEWS WHERE OWNER = :1 AND VIEW_NAME = :2";

pub(crate) const SEQUENCE_SQL: &str = "SELECT MIN_VALUE, MAX_VALUE, INCREMENT_BY, CYCLE_FLAG, ORDER_FLAG, \
    CACHE_SIZE, LAST_NUMBER FROM ALL_SEQUENCES WHERE SEQUENCE_OWNER = :1 AND SEQUENCE_NAME = :2";

pub(crate) fn sequence_ddl(schema: &str, name: &str, row: &[Value]) -> String {
    let number = |index: usize| text_at(row, index).unwrap_or_default();
    let cache = match i64_at(row, 5) {
        Some(cache) if cache > 0 => format!("CACHE {cache}"),
        _ => "NOCACHE".to_owned(),
    };
    format!(
        "CREATE SEQUENCE {}.{} START WITH {} INCREMENT BY {} MINVALUE {} MAXVALUE {} {} {} {cache}",
        quote(schema),
        quote(name),
        number(6),
        number(2),
        number(0),
        number(1),
        if text_at(row, 3).as_deref() == Some("Y") {
            "CYCLE"
        } else {
            "NOCYCLE"
        },
        if text_at(row, 4).as_deref() == Some("Y") {
            "ORDER"
        } else {
            "NOORDER"
        },
    )
}

pub(crate) const SYNONYM_SQL: &str = "SELECT TABLE_OWNER, TABLE_NAME, DB_LINK FROM ALL_SYNONYMS \
    WHERE OWNER = :1 AND SYNONYM_NAME = :2";

pub(crate) fn synonym_ddl(schema: &str, name: &str, row: &[Value]) -> Option<String> {
    let target = text_at(row, 1)?;
    let mut sql = if schema == "PUBLIC" {
        format!("CREATE PUBLIC SYNONYM {}", quote(name))
    } else {
        format!("CREATE SYNONYM {}.{}", quote(schema), quote(name))
    };
    sql.push_str(" FOR ");
    if let Some(owner) = text_at(row, 0).filter(|owner| !owner.is_empty()) {
        sql.push_str(&format!("{}.", quote(&owner)));
    }
    sql.push_str(&quote(&target));
    if let Some(link) = text_at(row, 2).filter(|link| !link.is_empty()) {
        sql.push_str(&format!("@{}", quote(&link)));
    }
    Some(sql)
}

pub(crate) const DB_LINK_SQL: &str = "SELECT USERNAME, HOST FROM ALL_DB_LINKS \
    WHERE OWNER = :1 AND DB_LINK = :2";

/// The link's password is the server's to keep, so the definition
/// names the user and host and leaves the credential out.
pub(crate) fn db_link_ddl(schema: &str, name: &str, row: &[Value]) -> String {
    let mut sql = if schema == "PUBLIC" {
        format!("CREATE PUBLIC DATABASE LINK {}", quote(name))
    } else {
        format!("CREATE DATABASE LINK {}", quote(name))
    };
    if let Some(user) = text_at(row, 0).filter(|user| !user.is_empty()) {
        sql.push_str(&format!(" CONNECT TO {}", quote(&user)));
    }
    if let Some(host) = text_at(row, 1).filter(|host| !host.is_empty()) {
        sql.push_str(&format!(" USING {}", crate::dialect::quote_text(&host)));
    }
    sql
}

pub(crate) const CHARSET_SQL: &str = "SELECT PARAMETER, VALUE FROM NLS_DATABASE_PARAMETERS \
    WHERE PARAMETER IN ('NLS_CHARACTERSET', 'NLS_NCHAR_CHARACTERSET')";

pub(crate) const COLLATIONS_SQL: &str =
    "SELECT DISTINCT COLLATION FROM ALL_TAB_COLUMNS WHERE COLLATION IS NOT NULL ORDER BY COLLATION";

pub(crate) fn text_at(row: &[Value], index: usize) -> Option<String> {
    match row.get(index)? {
        Value::Text(text) => Some(text.clone()),
        Value::Null => None,
        other => value_to_text(other),
    }
}

pub(crate) fn i64_at(row: &[Value], index: usize) -> Option<i64> {
    match row.get(index)? {
        Value::Int(integer) => Some(*integer),
        Value::Int32(integer) => Some(i64::from(*integer)),
        Value::UInt(integer) => i64::try_from(*integer).ok(),
        Value::Text(text) => text.trim().parse().ok(),
        Value::Decimal(decimal) => decimal.to_string().parse().ok(),
        _ => None,
    }
}

/// Whether two columns compare alike: the same declared type, so a
/// value read as text under one finds the rows the key matches.
pub(crate) fn compares_alike(left: Option<&ColumnInfo>, right: Option<&ColumnInfo>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            let declared = |column: &ColumnInfo| {
                column
                    .column_type
                    .catalog
                    .as_ref()
                    .map(|catalog| catalog.declaration.as_sql().to_ascii_uppercase())
            };
            declared(left) == declared(right) && declared(left).is_some()
        }
        _ => true,
    }
}

pub(crate) fn primary_key_columns(rows: &[Vec<Value>]) -> (Option<String>, Vec<String>) {
    let name = rows.first().and_then(|row| text_at(row, 0));
    let columns = rows.iter().filter_map(|row| text_at(row, 1)).collect();
    (name, columns)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(value: &str) -> Value {
        Value::Text(value.to_owned())
    }

    #[test]
    fn objects_query_binds_the_schema() {
        let (sql, params) = objects_query(Some("HR"));
        assert!(sql.contains("o.OWNER = :1 OR (o.OWNER = 'PUBLIC'"), "{sql}");
        assert_eq!(params, [text("HR")]);
        let (sql, params) = objects_query(None);
        assert!(!sql.contains(":1"), "{sql}");
        assert!(params.is_empty());
        assert!(sql.contains("MATERIALIZED VIEW"));
    }

    #[test]
    fn objects_map_kinds_partitions_and_trigger_parents() {
        let rows = vec![
            vec![text("HR"), text("EMP"), text("TABLE"), text("YES"), Value::Null],
            vec![text("HR"), text("EMP_V"), text("VIEW"), Value::Null, Value::Null],
            vec![text("HR"), text("EMP_TRG"), text("TRIGGER"), Value::Null, text("EMP")],
            vec![text("HR"), text("PKG"), text("PACKAGE"), Value::Null, Value::Null],
            vec![text("HR"), text("PKG"), text("PACKAGE BODY"), Value::Null, Value::Null],
            vec![text("HR"), text("EMP_T"), text("TYPE"), Value::Null, Value::Null],
            vec![text("HR"), text("EMP_T"), text("TYPE BODY"), Value::Null, Value::Null],
            vec![text("HR"), text("EMP_SYN"), text("SYNONYM"), Value::Null, Value::Null],
            vec![
                text("PUBLIC"),
                text("REMOTE"),
                text("DATABASE LINK"),
                Value::Null,
                Value::Null,
            ],
            vec![text("HR"), text("EMP_IX"), text("INDEX"), Value::Null, Value::Null],
        ];
        let objects = map_objects(rows);
        assert_eq!(objects.len(), 9);
        assert_eq!(objects[0].kind, ObjectKind::PartitionedTable);
        assert_eq!(objects[2].parent_table.as_deref(), Some("EMP"));
        assert_eq!(
            objects[3..].iter().map(|object| object.kind).collect::<Vec<_>>(),
            [
                ObjectKind::Package,
                ObjectKind::PackageBody,
                ObjectKind::Type,
                ObjectKind::TypeBody,
                ObjectKind::Synonym,
                ObjectKind::DbLink,
            ]
        );
    }

    #[test]
    fn columns_map_identity_virtual_and_default() {
        let rows = vec![
            vec![
                text("ID"),
                text("NUMBER"),
                Value::Null,
                Value::Int(22),
                Value::Null,
                Value::Null,
                Value::Int(10),
                Value::Int(0),
                text("N"),
                text("\"HR\".\"ISEQ$$_1\".nextval"),
                text("YES"),
                text("NO"),
                Value::Null,
                text("ALWAYS"),
            ],
            vec![
                text("FULL_NAME"),
                text("VARCHAR2"),
                Value::Null,
                Value::Int(200),
                Value::Int(100),
                text("C"),
                Value::Null,
                Value::Null,
                text("Y"),
                text("FIRST_NAME || ' ' || LAST_NAME"),
                text("NO"),
                text("YES"),
                text("computed"),
                Value::Null,
            ],
        ];
        let columns = map_columns(rows, &["ID".to_owned()]);
        assert!(columns[0].info.primary_key);
        assert!(columns[0].info.is_auto_increment);
        assert_eq!(columns[0].attributes.identity, IdentityStyle::GeneratedAlways);
        assert_eq!(columns[0].info.default, ColumnDefault::None);
        assert!(columns[1].info.is_generated);
        assert_eq!(columns[1].info.column_type.name, "VARCHAR2(100 CHAR)");
        assert!(columns[1].attributes.generated.is_some());
    }

    #[test]
    fn package_members_map_routines_and_types_with_their_package() {
        let routines = map_package_routines(vec![
            vec![text("CRM"), text("BILLING"), text("TOTAL"), Value::Int(1)],
            vec![text("CRM"), text("BILLING"), text("POST"), Value::Int(0)],
        ]);
        assert_eq!(routines[0].kind, ObjectKind::Function);
        assert_eq!(routines[1].kind, ObjectKind::Procedure);
        assert_eq!(routines[0].parent_table.as_deref(), Some("BILLING"));
        let types = map_package_types(vec![vec![text("CRM"), text("BILLING"), text("AMOUNT_LIST")]]);
        assert_eq!(types[0].kind, ObjectKind::Type);
        assert_eq!(types[0].parent_table.as_deref(), Some("BILLING"));
    }

    #[test]
    fn synonym_and_db_link_definitions_name_their_target_without_a_password() {
        let synonym = synonym_ddl("CRM", "REMOTE_EMP", &[text("HR"), text("EMPLOYEES"), text("REMOTE")]);
        assert_eq!(
            synonym.as_deref(),
            Some("CREATE SYNONYM \"CRM\".\"REMOTE_EMP\" FOR \"HR\".\"EMPLOYEES\"@\"REMOTE\"")
        );
        let public = synonym_ddl("PUBLIC", "EMP", &[text("HR"), text("EMPLOYEES"), Value::Null]);
        assert_eq!(
            public.as_deref(),
            Some("CREATE PUBLIC SYNONYM \"EMP\" FOR \"HR\".\"EMPLOYEES\"")
        );
        let link = db_link_ddl("PUBLIC", "REMOTE", &[text("SCOTT"), text("db.example:1521/ORCL")]);
        assert_eq!(
            link,
            "CREATE PUBLIC DATABASE LINK \"REMOTE\" CONNECT TO \"SCOTT\" USING 'db.example:1521/ORCL'"
        );
    }

    #[test]
    fn indexes_group_keys_and_mark_constraint_ownership() {
        let rows = vec![
            vec![
                text("EMP_PK"),
                text("UNIQUE"),
                text("NORMAL"),
                text("ID"),
                text("ASC"),
                Value::Null,
                text("P"),
            ],
            vec![
                text("EMP_NAME_IX"),
                text("NONUNIQUE"),
                text("FUNCTION-BASED NORMAL"),
                text("SYS_NC00002$"),
                text("DESC"),
                text("UPPER(\"NAME\")"),
                Value::Null,
            ],
        ];
        let indexes = map_indexes(rows);
        assert_eq!(indexes.len(), 2);
        assert!(indexes[0].info.primary);
        assert!(indexes[0].constraint_owned);
        assert_eq!(
            indexes[1].info.keys,
            [IndexKey::Expression {
                sql: "UPPER(\"NAME\")".to_owned(),
                descending: true
            }]
        );
    }

    #[test]
    fn foreign_keys_group_columns_and_actions() {
        let rows = vec![vec![
            text("EMP_DEPT_FK"),
            text("DEPT_ID"),
            text("HR"),
            text("DEPARTMENTS"),
            text("ID"),
            text("SET NULL"),
        ]];
        let keys = map_foreign_keys(rows);
        assert_eq!(keys[0].on_delete, Some(ReferentialAction::SetNull));
        assert_eq!(keys[0].on_update, None);
        assert_eq!(keys[0].ref_schema.as_deref(), Some("HR"));
    }
}
