//! How Oracle spells SQL: double-quoted names, `:1` binds, OFFSET/FETCH
//! paging, and literals the server reads the same under every NLS
//! setting.

use tablepro_core::DriverError;
use tablepro_core::admin::{
    ActivityDialect, ProcessAction, ProcessActivity, ProcessUnsupported, QUERY_TEXT_LIMIT, ServerProcess,
};
use tablepro_core::column::{
    BoolStorage, ColumnInfo, ColumnKind, ColumnType, FloatWidth, SqlExpression, TemporalZone, TextLength,
};
use tablepro_core::ddl::DdlDialect;
use tablepro_core::dialect::{
    BindError, BindTarget, DatabaseLayout, DialectCapabilities, InsertBatchLimits, InsertConflict, KeysetDirection,
    LikeCase, LikeForm, LiteralError, Placeholder, SqlDialect,
};
use tablepro_core::dump::{DumpDialect, DumpStatement};
use tablepro_core::edit::{CellExpression, MomentKind};
use tablepro_core::meta::{EngineRowId, EngineRowIdPart};
use tablepro_core::sql_syntax::{
    ExpressionSyntaxError, HistoryRecording, MAX_EXPRESSION_LEN, MAX_TYPE_LEN, SqlGrammar, TypeSyntaxError,
    parse_expression, parse_type,
};
use tablepro_core::statement::{BoundParam, ParamType};
use tablepro_core::value::{Temporal, Value};

use crate::protocol::ora_code;
use crate::types;

/// The grammar the editor splits and validates with.
pub(crate) const GRAMMAR: SqlGrammar = SqlGrammar::Oracle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OracleDialect {
    major_version: u32,
}

impl OracleDialect {
    pub fn new(major_version: u32) -> Self {
        Self { major_version }
    }

    pub fn major_version(&self) -> u32 {
        self.major_version
    }
}

pub(crate) fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub(crate) fn quote_text(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

impl SqlDialect for OracleDialect {
    fn capabilities(&self) -> DialectCapabilities {
        DialectCapabilities {
            exact_row_counts: true,
            insert_conflict: InsertConflict::Refused,
        }
    }

    fn grammar(&self) -> SqlGrammar {
        GRAMMAR
    }

    fn database_layout(&self) -> DatabaseLayout {
        // One connection reads every schema (user) in the database.
        DatabaseLayout::AsSchemas
    }

    fn quote_identifier(&self, name: &str) -> String {
        quote(name)
    }

    fn placeholder(&self, ordinal: usize, value: Value, target: BindTarget<'_>) -> Result<Placeholder, BindError> {
        let marker = format!(":{}", ordinal + 1);
        let param_type = match target {
            BindTarget::Pattern | BindTarget::EngineRowId(_) => ParamType::Text,
            BindTarget::Column(column) => param_type_for(column)?,
        };
        // An interval with both halves has no single conversion, so it
        // travels as a literal instead of a bind.
        if let Value::Interval(interval) = &value {
            if interval.months != 0 && (interval.days != 0 || interval.microseconds != 0) {
                return Ok(Placeholder::inline(interval_literal(interval)));
            }
        }
        let sql = match &param_type {
            // The client binds text, so a date or timestamp names its
            // format rather than depending on the session's NLS settings.
            ParamType::Date => format!("TO_DATE({marker}, 'YYYY-MM-DD')"),
            ParamType::Timestamp => format!("TO_TIMESTAMP({marker}, 'YYYY-MM-DD HH24:MI:SS.FF')"),
            ParamType::TimestampTz => {
                format!("TO_TIMESTAMP_TZ({marker}, 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM')")
            }
            ParamType::Interval => match &value {
                Value::Interval(interval) if interval.days == 0 && interval.microseconds == 0 => {
                    format!("TO_YMINTERVAL({marker})")
                }
                _ => format!("TO_DSINTERVAL({marker})"),
            },
            ParamType::ServerText(cast) => format!("CAST({marker} AS {cast})"),
            _ => marker,
        };
        Ok(Placeholder::bound(sql, BoundParam::new(value, param_type)?))
    }

    fn literal(&self, value: &Value, column: &ColumnType) -> Result<String, LiteralError> {
        literal(value, column)
    }

    fn escape_like_text(&self, text: &str) -> String {
        let mut escaped = String::with_capacity(text.len());
        for character in text.chars() {
            if matches!(character, '!' | '%' | '_') {
                escaped.push('!');
            }
            escaped.push(character);
        }
        escaped
    }

    /// Oracle has no ILIKE; UPPER on both sides is the insensitive form.
    fn like_predicate(&self, column_sql: &str, pattern_sql: &str, form: LikeForm) -> String {
        let (left, right) = match form.case {
            LikeCase::Insensitive => (format!("UPPER({column_sql})"), format!("UPPER({pattern_sql})")),
            LikeCase::EngineDefault => (column_sql.to_owned(), pattern_sql.to_owned()),
        };
        let operator = if form.negated { "NOT LIKE" } else { "LIKE" };
        match form.escaped {
            true => format!("{left} {operator} {right} ESCAPE '!'"),
            false => format!("{left} {operator} {right}"),
        }
    }

    fn row_window(&self, order_by: Option<&str>, limit: u64, offset: u64) -> String {
        let order = order_by
            .map(str::trim)
            .filter(|order| !order.is_empty())
            .map_or_else(String::new, |order| format!(" ORDER BY {order}"));
        format!("{order} OFFSET {offset} ROWS FETCH NEXT {limit} ROWS ONLY")
    }

    /// Oracle compares row values directly: `(a, b) > (:1, :2)`.
    fn row_value_after(&self, key_sql: &[String], markers: &[String], direction: KeysetDirection) -> String {
        format!(
            "({}) {} ({})",
            key_sql.join(", "),
            direction.comparison(),
            markers.join(", ")
        )
    }

    /// The ROWID fallback for a table with no key. Core's row-address
    /// enum has no Oracle variant yet, so the single-part SQLite one
    /// carries it; the projection and predicate are Oracle's.
    fn engine_row_id(&self, id: EngineRowId) -> Option<String> {
        match id {
            EngineRowId::SqliteRowid => Some(format!(
                "ROWID AS {}",
                quote(EngineRowIdPart::SqliteRowid.projection_alias())
            )),
            _ => None,
        }
    }

    fn engine_row_id_column(&self, part: EngineRowIdPart) -> Option<String> {
        match part {
            EngineRowIdPart::SqliteRowid => Some("ROWID".to_owned()),
            _ => None,
        }
    }

    fn parse_type(&self, text: &str) -> Result<ColumnType, TypeSyntaxError> {
        if let Ok(parsed) = parse_type(GRAMMAR, text, MAX_TYPE_LEN) {
            return Ok(types::column_type_from_text(&parsed.text));
        }
        // The grammar is not Oracle's, so a type it cannot read may
        // still be one Oracle spells; check those word by word.
        let text = text.trim();
        if text.is_empty() {
            return Err(TypeSyntaxError::Empty);
        }
        if text.chars().count() > MAX_TYPE_LEN {
            return Err(TypeSyntaxError::TooLong { max: MAX_TYPE_LEN });
        }
        types::oracle_type_text(text)
            .map(|text| types::column_type_from_text(&text))
            .ok_or(TypeSyntaxError::Invalid)
    }

    fn parse_expression(&self, text: &str) -> Result<SqlExpression, ExpressionSyntaxError> {
        let parsed = parse_expression(GRAMMAR, text, MAX_EXPRESSION_LEN)?;
        Ok(SqlExpression::from_catalog_text(parsed.text))
    }

    fn history_recording(&self, sql: &str) -> HistoryRecording {
        GRAMMAR.history_recording(sql)
    }

    fn ddl(&self) -> Option<&dyn DdlDialect> {
        Some(self)
    }

    fn activity(&self) -> Option<&dyn ActivityDialect> {
        Some(self)
    }

    fn dump(&self) -> Option<&dyn DumpDialect> {
        Some(self)
    }

    fn cell_expressions(&self) -> &'static [CellExpression] {
        const MOMENT: &[MomentKind] = &[MomentKind::Timestamp, MomentKind::Date];
        const EXPRESSIONS: &[CellExpression] = &[
            CellExpression::new("SYSDATE", MOMENT, &["NOW()", "NOW"]),
            CellExpression::new("SYSTIMESTAMP", MOMENT, &[]),
            CellExpression::new("CURRENT_TIMESTAMP", MOMENT, &[]),
            CellExpression::new("CURRENT_DATE", MOMENT, &[]),
            CellExpression::new("LOCALTIMESTAMP", MOMENT, &[]),
        ];
        EXPRESSIONS
    }

    fn update_sets_default(&self) -> bool {
        true
    }

    /// A CLOB takes no `=` and an XMLType no LIKE, so both meet text
    /// through a bounded substring.
    fn text_operand(&self, column: &ColumnInfo) -> Option<String> {
        let name = quote(&column.name);
        let declared = column
            .column_type
            .catalog
            .as_ref()
            .map_or(column.column_type.name.as_str(), |catalog| catalog.declaration.as_sql())
            .to_ascii_uppercase();
        if declared.starts_with("CLOB") || declared.starts_with("NCLOB") || declared == "LONG" {
            Some(format!("DBMS_LOB.SUBSTR({name}, 4000, 1)"))
        } else if matches!(column.column_type.kind, ColumnKind::Xml) {
            Some(format!("XMLSERIALIZE(CONTENT {name} AS VARCHAR2(4000))"))
        } else {
            None
        }
    }

    fn equality_as_text(&self, column: &ColumnInfo) -> bool {
        self.text_operand(column).is_some()
    }

    /// Before 23c an INSERT takes one row per VALUES; a batch is cut
    /// into single-row statements rather than INSERT ALL, whose shape
    /// the builders do not write.
    fn insert_batch_limits(&self) -> InsertBatchLimits {
        InsertBatchLimits {
            rows: 1,
            ..InsertBatchLimits::DEFAULT
        }
    }

    /// Oracle has no INSERT ... DEFAULT VALUES.
    fn insert_default_row(&self, _table_sql: &str) -> Option<String> {
        None
    }

    fn key_probe(&self, table_sql: &str, predicate_sql: &str) -> String {
        format!(
            "SELECT COUNT(*) FROM (SELECT 1 AS one FROM {table_sql} WHERE {predicate_sql} FETCH FIRST 2 ROWS ONLY) probe"
        )
    }
}

/// The parameter type a column takes.
fn param_type_for(column: &ColumnInfo) -> Result<ParamType, BindError> {
    let column_type = &column.column_type;
    Ok(match &column_type.kind {
        ColumnKind::Bool(BoolStorage::Native) => ParamType::Bool,
        ColumnKind::Bool(BoolStorage::Integer) => ParamType::Int64,
        ColumnKind::Integer(_) => ParamType::Int64,
        ColumnKind::Decimal { .. } | ColumnKind::Money { .. } => ParamType::Decimal,
        ColumnKind::Float(FloatWidth::F32) => ParamType::Float32,
        ColumnKind::Float(FloatWidth::F64) => ParamType::Float64,
        ColumnKind::Text {
            length: TextLength::Fixed(_),
        } => ParamType::FixedText,
        ColumnKind::Text { .. } | ColumnKind::Enum { .. } | ColumnKind::Xml | ColumnKind::Json { .. } => {
            ParamType::Text
        }
        ColumnKind::Bytes { .. } => ParamType::Bytes,
        ColumnKind::Uuid => ParamType::Uuid,
        ColumnKind::Date => ParamType::Date,
        ColumnKind::Time { .. } => ParamType::Time,
        ColumnKind::Timestamp {
            zone: TemporalZone::Offset,
            ..
        } => ParamType::TimestampTz,
        ColumnKind::Timestamp { .. } => ParamType::Timestamp,
        ColumnKind::Interval => ParamType::Interval,
        ColumnKind::Spatial
        | ColumnKind::Variant
        | ColumnKind::Other
        | ColumnKind::Composite
        | ColumnKind::Network(_)
        | ColumnKind::BitString { .. }
        | ColumnKind::Array { .. } => match &column_type.catalog {
            Some(catalog) => ParamType::ServerText(catalog.cast_target.clone()),
            None => {
                return Err(BindError::MissingCatalogType {
                    column: column.name.clone(),
                });
            }
        },
    })
}

pub(crate) fn literal(value: &Value, column: &ColumnType) -> Result<String, LiteralError> {
    Ok(match value {
        Value::Null => "NULL".to_owned(),
        Value::Bool(flag) => if *flag { "TRUE" } else { "FALSE" }.to_owned(),
        Value::Int32(integer) => integer.to_string(),
        Value::Int(integer) => integer.to_string(),
        Value::UInt(integer) => integer.to_string(),
        Value::WideInt(integer) => integer.to_string(),
        Value::Decimal(decimal) if decimal.is_finite() => decimal.to_string(),
        Value::Float32(real) => float_literal(f64::from(*real), true),
        Value::Float64(real) => float_literal(*real, false),
        Value::Text(text) => quote_text(text),
        Value::Json(json) => quote_text(json.as_str()),
        Value::Other(other) => quote_text(&other.text),
        // An empty RAW is NULL in Oracle, as an empty string is.
        Value::Bytes(bytes) if bytes.is_empty() => "NULL".to_owned(),
        Value::Bytes(bytes) => format!("HEXTORAW('{}')", tablepro_core::hex::encode_lower(bytes)),
        Value::Uuid(uuid) => format!("HEXTORAW('{}')", uuid.simple()),
        Value::Date(Temporal::Finite(date)) => format!("DATE '{}'", date.format("%Y-%m-%d")),
        Value::Timestamp(Temporal::Finite(stamp)) => {
            format!("TIMESTAMP '{}'", stamp.format("%Y-%m-%d %H:%M:%S%.f"))
        }
        Value::TimestampTz(Temporal::Finite(stamp)) => {
            format!("TIMESTAMP '{}'", stamp.to_datetime().format("%Y-%m-%d %H:%M:%S%.f %:z"))
        }
        Value::Interval(interval) => interval_literal(interval),
        Value::Undecodable(undecodable) => {
            return Err(LiteralError::Undecodable {
                reason: format!("{:?}", undecodable.reason),
            });
        }
        other => {
            let _ = column;
            return Err(LiteralError::Unrepresentable {
                found: other.variant_name(),
            });
        }
    })
}

fn float_literal(real: f64, single: bool) -> String {
    let family = if single { "BINARY_FLOAT" } else { "BINARY_DOUBLE" };
    if real.is_nan() {
        format!("{family}_NAN")
    } else if real.is_infinite() {
        if real.is_sign_negative() {
            format!("-{family}_INFINITY")
        } else {
            format!("{family}_INFINITY")
        }
    } else {
        format!("{real:?}")
    }
}

pub(crate) fn interval_literal(interval: &tablepro_core::value::SqlInterval) -> String {
    let mut parts = Vec::new();
    if interval.months != 0 || (interval.days == 0 && interval.microseconds == 0) {
        let years = interval.months / 12;
        let months = interval.months % 12;
        parts.push(format!("INTERVAL '{years}-{months}' YEAR TO MONTH"));
    }
    if interval.days != 0 || interval.microseconds != 0 {
        parts.push(format!(
            "INTERVAL '{}' DAY TO SECOND",
            crate::protocol::interval_text(interval)
        ));
    }
    match parts.len() {
        1 => parts.concat(),
        _ => format!("({})", parts.join(" + ")),
    }
}

impl ActivityDialect for OracleDialect {
    fn processes_sql(&self) -> String {
        format!(
            "SELECT s.SID AS process_id, TO_CHAR(s.SERIAL#) AS session_key, s.SQL_ID AS statement_key, \
             s.USERNAME AS user_name, SYS_CONTEXT('USERENV', 'DB_NAME') AS database_name, \
             s.MACHINE AS client, s.PROGRAM AS application, \
             CASE s.COMMAND WHEN 0 THEN NULL WHEN 2 THEN 'INSERT' WHEN 3 THEN 'SELECT' \
             WHEN 6 THEN 'UPDATE' WHEN 7 THEN 'DELETE' WHEN 26 THEN 'LOCK TABLE' \
             ELSE 'COMMAND ' || TO_CHAR(s.COMMAND) END AS command, \
             s.STATUS AS state, CASE WHEN s.TADDR IS NULL THEN 0 ELSE 1 END AS open_transactions, \
             s.LAST_CALL_ET AS seconds, SUBSTR(q.SQL_FULLTEXT, 1, {QUERY_TEXT_LIMIT}) AS query_text \
             FROM V$SESSION s \
             LEFT JOIN V$SQL q ON q.SQL_ID = s.SQL_ID AND q.CHILD_NUMBER = s.SQL_CHILD_NUMBER \
             WHERE s.TYPE = 'USER' AND s.USERNAME IS NOT NULL \
             AND s.SID <> TO_NUMBER(SYS_CONTEXT('USERENV', 'SID')) \
             ORDER BY s.LAST_CALL_ET DESC, s.SID"
        )
    }

    fn process_actions(&self) -> &'static [ProcessAction] {
        &[ProcessAction::Cancel, ProcessAction::Terminate]
    }

    fn process_action_sql(&self, action: ProcessAction, process: &ServerProcess) -> Result<String, ProcessUnsupported> {
        // The serial number tells this session from the next one given
        // the same SID; without it no action can be sure of its target.
        let serial = process
            .session_key
            .as_deref()
            .and_then(|key| key.trim().parse::<i64>().ok())
            .ok_or(ProcessUnsupported(action))?;
        Ok(match action {
            ProcessAction::Cancel => format!("ALTER SYSTEM CANCEL SQL '{},{serial}'", process.id),
            ProcessAction::Terminate => format!("ALTER SYSTEM KILL SESSION '{},{serial}' IMMEDIATE", process.id),
        })
    }

    fn process_activity(&self, state: Option<&str>, _command: Option<&str>) -> ProcessActivity {
        match state.map(str::to_ascii_uppercase).as_deref() {
            Some("ACTIVE") => ProcessActivity::Running,
            Some("INACTIVE") => ProcessActivity::Idle,
            _ => ProcessActivity::Other,
        }
    }

    fn process_action_missed(&self, error: &DriverError) -> bool {
        // Session does not exist, is not a user session, or is already
        // marked for kill.
        matches!(ora_code(error), Some(26 | 29 | 30 | 31))
    }
}

impl DumpDialect for OracleDialect {
    fn header(&self) -> String {
        "\n-- Oracle dump. Load with SQL*Plus, SQLcl or TablePro's import.\n".to_owned()
    }

    /// A PL/SQL body ends at a slash on its own line in Oracle's
    /// clients, which is also how the import reads it back.
    fn statement(&self, statement: &DumpStatement) -> String {
        match statement.body {
            true => format!("{}\n/\n", statement.sql.trim_end_matches([';', '\n', ' '])),
            false => format!("{};\n", statement.sql),
        }
    }
}

#[cfg(test)]
mod tests {
    use tablepro_core::column::ColumnDefault;

    use super::*;

    fn dialect() -> OracleDialect {
        OracleDialect::new(19)
    }

    fn column(declared: &str) -> ColumnInfo {
        ColumnInfo {
            name: "c".to_owned(),
            column_type: types::column_type_from_text(declared),
            nullable: true,
            primary_key: false,
            is_auto_increment: false,
            is_generated: false,
            partition_scoped: false,
            default: ColumnDefault::None,
            comment: None,
        }
    }

    #[test]
    fn identifiers_and_text_are_quoted_oracles_way() {
        assert_eq!(dialect().quote_identifier("a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_text("O'Brien"), "'O''Brien'");
        assert_eq!(dialect().escape_like_text("50%_!"), "50!%!_!!");
        assert_eq!(
            dialect().like_predicate("\"c\"", ":1", LikeForm::contains()),
            "\"c\" LIKE :1 ESCAPE '!'"
        );
        assert_eq!(
            dialect().like_predicate("\"c\"", ":1", LikeForm::insensitive(false)),
            "UPPER(\"c\") LIKE UPPER(:1)"
        );
    }

    #[test]
    fn paging_is_offset_fetch_with_or_without_a_sort() {
        assert_eq!(
            dialect().row_window(None, 25, 50),
            " OFFSET 50 ROWS FETCH NEXT 25 ROWS ONLY"
        );
        assert_eq!(
            dialect().row_window(Some("\"ID\" DESC"), 25, 50),
            " ORDER BY \"ID\" DESC OFFSET 50 ROWS FETCH NEXT 25 ROWS ONLY"
        );
        assert_eq!(
            dialect().row_value_after(
                &["\"a\"".to_owned(), "\"b\"".to_owned()],
                &[":1".to_owned(), ":2".to_owned()],
                KeysetDirection::After
            ),
            "(\"a\", \"b\") > (:1, :2)"
        );
    }

    #[test]
    fn binds_are_numbered_and_dates_name_their_format() {
        let bound = dialect()
            .placeholder(2, Value::Int(7), BindTarget::Column(&column("NUMBER(10,0)")))
            .unwrap();
        assert_eq!(bound.sql, ":3");
        assert_eq!(
            bound.param.as_ref().map(BoundParam::param_type),
            Some(&ParamType::Int64)
        );

        let stamp = chrono::NaiveDate::from_ymd_opt(2024, 1, 2)
            .and_then(|date| date.and_hms_opt(3, 4, 5))
            .unwrap();
        let bound = dialect()
            .placeholder(
                0,
                Value::Timestamp(Temporal::Finite(stamp)),
                BindTarget::Column(&column("DATE")),
            )
            .unwrap();
        assert_eq!(bound.sql, "TO_TIMESTAMP(:1, 'YYYY-MM-DD HH24:MI:SS.FF')");
    }

    #[test]
    fn literals_spell_oracle_values() {
        let text = column("VARCHAR2(10)").column_type;
        let dialect = dialect();
        assert_eq!(
            dialect.literal(&Value::Bytes(vec![0xab, 0x01]), &text).unwrap(),
            "HEXTORAW('ab01')"
        );
        assert_eq!(dialect.literal(&Value::Bool(true), &text).unwrap(), "TRUE");
        let date = chrono::NaiveDate::from_ymd_opt(2024, 1, 2).unwrap();
        assert_eq!(
            dialect.literal(&Value::Date(Temporal::Finite(date)), &text).unwrap(),
            "DATE '2024-01-02'"
        );
        let stamp = date.and_hms_milli_opt(3, 4, 5, 250).unwrap();
        assert_eq!(
            dialect
                .literal(&Value::Timestamp(Temporal::Finite(stamp)), &text)
                .unwrap(),
            "TIMESTAMP '2024-01-02 03:04:05.250'"
        );
        assert_eq!(
            dialect.literal(&Value::Float64(f64::INFINITY), &text).unwrap(),
            "BINARY_DOUBLE_INFINITY"
        );
        assert_eq!(
            interval_literal(&tablepro_core::value::SqlInterval {
                months: 14,
                days: 1,
                microseconds: 0
            }),
            "(INTERVAL '1-2' YEAR TO MONTH + INTERVAL '1 00:00:00.000000' DAY TO SECOND)"
        );
    }

    #[test]
    fn typed_oracle_types_parse() {
        let dialect = dialect();
        assert_eq!(
            dialect.parse_type("VARCHAR2(255 CHAR)").unwrap().kind,
            ColumnKind::Text {
                length: TextLength::Varying(255)
            }
        );
        assert_eq!(dialect.parse_type("NUMBER(10,2)").unwrap().name, "NUMBER(10,2)");
        assert!(dialect.parse_type("INT; DROP TABLE t").is_err());
    }

    #[test]
    fn sessions_are_listed_and_ended_by_sid_and_serial() {
        let dialect = dialect();
        assert!(dialect.processes_sql().contains("V$SESSION"));
        let mut process = ServerProcess::new(42);
        process.session_key = Some("1234".to_owned());
        assert_eq!(
            dialect
                .process_action_sql(ProcessAction::Terminate, &process)
                .as_deref(),
            Ok("ALTER SYSTEM KILL SESSION '42,1234' IMMEDIATE")
        );
        assert_eq!(
            dialect.process_action_sql(ProcessAction::Cancel, &process).as_deref(),
            Ok("ALTER SYSTEM CANCEL SQL '42,1234'")
        );
        assert_eq!(dialect.process_activity(Some("ACTIVE"), None), ProcessActivity::Running);
        assert_eq!(dialect.process_activity(Some("INACTIVE"), None), ProcessActivity::Idle);
    }
}
