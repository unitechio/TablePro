//! Oracle type names as the catalogue spells them, read into the core's
//! column kinds, and written back as declarations DDL can splice.

use tablepro_core::column::{
    BoolStorage, CatalogType, ColumnKind, ColumnType, FloatWidth, IntegerKind, IntegerWidth, ReadForm, ResultColumn,
    SqlTypeExpr, TemporalZone, TextLength,
};

/// The pieces of one `ALL_TAB_COLUMNS` row that spell its type.
#[derive(Debug, Clone, Default)]
pub(crate) struct CatalogTypeParts {
    pub data_type: String,
    pub data_type_owner: Option<String>,
    pub data_length: Option<i64>,
    pub char_length: Option<i64>,
    pub char_used: Option<String>,
    pub data_precision: Option<i64>,
    pub data_scale: Option<i64>,
}

impl CatalogTypeParts {
    /// The declaration as CREATE TABLE writes it, such as
    /// `VARCHAR2(255 CHAR)` or `NUMBER(10,2)`.
    pub fn declaration(&self) -> String {
        let base = self.data_type.trim().to_ascii_uppercase();
        match base.as_str() {
            "VARCHAR2" | "NVARCHAR2" | "CHAR" | "NCHAR" => {
                let length = self.char_length.filter(|length| *length > 0).or(self.data_length);
                match length {
                    // The national types count characters only, so the
                    // qualifier would say nothing.
                    Some(length) if base.starts_with('N') => format!("{base}({length})"),
                    Some(length) => {
                        let unit = if self.char_used.as_deref() == Some("C") {
                            " CHAR"
                        } else {
                            " BYTE"
                        };
                        format!("{base}({length}{unit})")
                    }
                    None => base,
                }
            }
            "RAW" => match self.data_length {
                Some(length) if length > 0 => format!("RAW({length})"),
                _ => base,
            },
            "NUMBER" => match (self.data_precision, self.data_scale) {
                (Some(precision), Some(scale)) if scale != 0 => format!("NUMBER({precision},{scale})"),
                (Some(precision), _) => format!("NUMBER({precision})"),
                (None, Some(scale)) if scale != 0 => format!("NUMBER(*,{scale})"),
                _ => "NUMBER".to_owned(),
            },
            // FLOAT's precision is binary; 126 is the default it takes
            // when none was written.
            "FLOAT" => match self.data_precision {
                Some(precision) if precision != 126 => format!("FLOAT({precision})"),
                _ => "FLOAT".to_owned(),
            },
            // TIMESTAMP and INTERVAL carry their precision inside
            // DATA_TYPE itself, as in TIMESTAMP(6) WITH TIME ZONE.
            _ => match &self.data_type_owner {
                Some(owner) if !owner.is_empty() && !is_builtin(&base) => {
                    format!("{}.{}", quote(owner), quote(&self.data_type))
                }
                _ => self.data_type.trim().to_owned(),
            },
        }
    }

    pub fn column_type(&self) -> ColumnType {
        let declaration = self.declaration();
        ColumnType {
            name: declaration.clone(),
            kind: kind_for(&declaration),
            catalog: Some(CatalogType {
                cast_target: SqlTypeExpr::from_catalog_text(cast_target(&declaration)),
                declaration: SqlTypeExpr::from_catalog_text(declaration),
            }),
            dynamic_storage: true,
            read_form: read_form(&self.data_type),
        }
    }
}

fn is_builtin(base: &str) -> bool {
    matches!(
        base,
        "XMLTYPE" | "JSON" | "BOOLEAN" | "BFILE" | "ROWID" | "UROWID" | "LONG" | "LONG RAW"
    ) || base.starts_with("TIMESTAMP")
        || base.starts_with("INTERVAL")
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The type a bound text value is cast to. A length would truncate
/// silently, so text and raw keep the widest their family takes; a
/// timestamp keeps its precision and zone, which are the type.
pub(crate) fn cast_target(declaration: &str) -> String {
    let upper = declaration.trim().to_ascii_uppercase();
    let base = base_name(&upper);
    match base {
        "VARCHAR2" | "CHAR" => "VARCHAR2(32767)".to_owned(),
        "NVARCHAR2" | "NCHAR" => "NVARCHAR2(16383)".to_owned(),
        "RAW" => "RAW(32767)".to_owned(),
        "NUMBER" | "FLOAT" => "NUMBER".to_owned(),
        _ => declaration.trim().to_owned(),
    }
}

/// A result column from the helper's type name for it.
pub(crate) fn result_column(name: String, type_name: &str) -> ResultColumn {
    let type_name = type_name.trim();
    ResultColumn::new(
        name,
        ColumnType {
            name: type_name.to_owned(),
            kind: kind_for(type_name),
            catalog: (!type_name.is_empty()).then(|| CatalogType {
                declaration: SqlTypeExpr::from_catalog_text(type_name.to_owned()),
                cast_target: SqlTypeExpr::from_catalog_text(cast_target(type_name)),
            }),
            dynamic_storage: true,
            read_form: read_form(type_name),
        },
    )
}

fn read_form(type_name: &str) -> ReadForm {
    match kind_for(type_name) {
        ColumnKind::Other | ColumnKind::Composite | ColumnKind::Spatial => ReadForm::ServerText,
        _ => ReadForm::Native,
    }
}

/// The first word of a type name, uppercased: `TIMESTAMP(6) WITH TIME
/// ZONE` gives `TIMESTAMP`, `INTERVAL DAY(2) TO SECOND(6)` gives
/// `INTERVAL`.
pub(crate) fn base_name(upper: &str) -> &str {
    let end = upper
        .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
        .unwrap_or(upper.len());
    upper.get(..end).unwrap_or(upper)
}

/// The numbers inside the first parentheses, as in `NUMBER(10,2)`.
fn arguments(upper: &str) -> Vec<Option<i64>> {
    let Some(open) = upper.find('(') else {
        return Vec::new();
    };
    let Some(close) = upper[open..].find(')') else {
        return Vec::new();
    };
    upper[open + 1..open + close]
        .split(',')
        .map(|part| {
            part.trim()
                .trim_end_matches("CHAR")
                .trim_end_matches("BYTE")
                .trim()
                .parse()
                .ok()
        })
        .collect()
}

fn argument(upper: &str, index: usize) -> Option<u32> {
    arguments(upper)
        .get(index)
        .copied()
        .flatten()
        .and_then(|value| u32::try_from(value).ok())
}

/// What an Oracle type holds. `DATE` is a timestamp to the second, so
/// it reads as one; a plain `NUMBER` is a decimal of no stated scale.
pub(crate) fn kind_for(type_name: &str) -> ColumnKind {
    let upper = type_name.trim().to_ascii_uppercase();
    let base = base_name(&upper);
    match base {
        "NUMBER" | "DECIMAL" | "DEC" | "NUMERIC" => number_kind(&upper),
        "INTEGER" | "INT" | "SMALLINT" => ColumnKind::Decimal {
            precision: Some(38),
            scale: Some(0),
        },
        "FLOAT" | "BINARY_DOUBLE" | "DOUBLE" => ColumnKind::Float(FloatWidth::F64),
        "BINARY_FLOAT" | "REAL" => ColumnKind::Float(FloatWidth::F32),
        "VARCHAR2" | "NVARCHAR2" | "VARCHAR" => ColumnKind::Text {
            length: varying(argument(&upper, 0)),
        },
        "CHAR" | "NCHAR" | "CHARACTER" => ColumnKind::Text {
            length: argument(&upper, 0).map_or(TextLength::Fixed(1), TextLength::Fixed),
        },
        "CLOB" | "NCLOB" | "LONG" => ColumnKind::Text {
            length: TextLength::Unbounded,
        },
        "RAW" => ColumnKind::Bytes {
            length: varying(argument(&upper, 0)),
        },
        "BLOB" | "BFILE" => ColumnKind::Bytes {
            length: TextLength::Unbounded,
        },
        "DATE" => ColumnKind::Timestamp {
            fractional_digits: Some(0),
            zone: TemporalZone::Naive,
        },
        "TIMESTAMP" => ColumnKind::Timestamp {
            fractional_digits: Some(
                argument(&upper, 0)
                    .and_then(|digits| u8::try_from(digits).ok())
                    .unwrap_or(6),
            ),
            zone: if upper.contains("TIME ZONE") {
                TemporalZone::Offset
            } else {
                TemporalZone::Naive
            },
        },
        "INTERVAL" => ColumnKind::Interval,
        "BOOLEAN" => ColumnKind::Bool(BoolStorage::Native),
        "JSON" => ColumnKind::Json { binary: true },
        "XMLTYPE" => ColumnKind::Xml,
        "ROWID" | "UROWID" => ColumnKind::Text {
            length: TextLength::Varying(4000),
        },
        _ if upper == "LONG RAW" => ColumnKind::Bytes {
            length: TextLength::Unbounded,
        },
        _ => ColumnKind::Other,
    }
}

fn varying(length: Option<u32>) -> TextLength {
    length.map_or(TextLength::Unbounded, TextLength::Varying)
}

fn number_kind(upper: &str) -> ColumnKind {
    let precision = argument(upper, 0);
    let scale = arguments(upper).get(1).copied().flatten();
    match (precision, scale) {
        // A whole number that fits an i64 edits as an integer; wider
        // than that it stays a decimal so no digit is lost.
        (Some(precision), None | Some(0)) if precision <= 18 => ColumnKind::Integer(IntegerKind {
            width: IntegerWidth::W64,
            signed: true,
        }),
        (precision, scale) => ColumnKind::Decimal {
            precision,
            // A negative scale rounds left of the point; the kind has
            // no spelling for it, so it says none.
            scale: match scale {
                Some(scale) => u32::try_from(scale).ok(),
                None => precision.map(|_| 0),
            },
        },
    }
}

/// A typed type the grammar would not read, checked against the words
/// Oracle type names are made of: `VARCHAR2(255 CHAR)`, `INTERVAL DAY
/// TO SECOND`, a user type as `HR.ADDRESS_T`. Anything else is refused
/// rather than spliced into DDL.
pub(crate) fn oracle_type_text(text: &str) -> Option<String> {
    let text = text.trim();
    if text.is_empty() || text.len() > 512 {
        return None;
    }
    if !text
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || " _(),.*\"".contains(character))
    {
        return None;
    }
    let mut depth = 0i32;
    for character in text.chars() {
        match character {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return None;
        }
    }
    if depth != 0 {
        return None;
    }
    const WORDS: &[&str] = &[
        "VARCHAR2",
        "NVARCHAR2",
        "VARCHAR",
        "CHAR",
        "NCHAR",
        "CHARACTER",
        "VARYING",
        "BYTE",
        "NUMBER",
        "DECIMAL",
        "DEC",
        "NUMERIC",
        "INTEGER",
        "INT",
        "SMALLINT",
        "FLOAT",
        "BINARY_FLOAT",
        "BINARY_DOUBLE",
        "REAL",
        "DATE",
        "TIMESTAMP",
        "WITH",
        "LOCAL",
        "TIME",
        "ZONE",
        "INTERVAL",
        "YEAR",
        "MONTH",
        "DAY",
        "HOUR",
        "MINUTE",
        "SECOND",
        "TO",
        "RAW",
        "LONG",
        "BLOB",
        "CLOB",
        "NCLOB",
        "BFILE",
        "BOOLEAN",
        "JSON",
        "XMLTYPE",
        "ROWID",
        "UROWID",
    ];
    let words: Vec<String> = text
        .split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
        .filter(|word| !word.is_empty() && !word.chars().all(|character| character.is_ascii_digit()))
        .map(str::to_ascii_uppercase)
        .collect();
    // A user type is one name, or a schema and a name; every other word
    // has to be one Oracle spells a built-in type with.
    let named = words.iter().all(|word| WORDS.contains(&word.as_str()));
    if named || words.len() <= 2 {
        Some(text.to_owned())
    } else {
        None
    }
}

/// A column type from text the user typed, already validated.
pub(crate) fn column_type_from_text(text: &str) -> ColumnType {
    ColumnType {
        name: text.to_owned(),
        kind: kind_for(text),
        catalog: Some(CatalogType {
            declaration: SqlTypeExpr::from_catalog_text(text.to_owned()),
            cast_target: SqlTypeExpr::from_catalog_text(cast_target(text)),
        }),
        dynamic_storage: true,
        read_form: read_form(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(data_type: &str) -> CatalogTypeParts {
        CatalogTypeParts {
            data_type: data_type.to_owned(),
            ..CatalogTypeParts::default()
        }
    }

    #[test]
    fn declarations_spell_the_catalogue_type() {
        let mut varchar = parts("VARCHAR2");
        varchar.char_length = Some(255);
        varchar.char_used = Some("C".to_owned());
        assert_eq!(varchar.declaration(), "VARCHAR2(255 CHAR)");

        let mut number = parts("NUMBER");
        number.data_precision = Some(10);
        number.data_scale = Some(2);
        assert_eq!(number.declaration(), "NUMBER(10,2)");
        number.data_scale = Some(0);
        assert_eq!(number.declaration(), "NUMBER(10)");
        assert_eq!(parts("NUMBER").declaration(), "NUMBER");

        let mut raw = parts("RAW");
        raw.data_length = Some(16);
        assert_eq!(raw.declaration(), "RAW(16)");
        assert_eq!(
            parts("TIMESTAMP(6) WITH TIME ZONE").declaration(),
            "TIMESTAMP(6) WITH TIME ZONE"
        );

        let mut user = parts("ADDRESS_T");
        user.data_type_owner = Some("HR".to_owned());
        assert_eq!(user.declaration(), "\"HR\".\"ADDRESS_T\"");
    }

    #[test]
    fn kinds_read_oracle_types() {
        assert_eq!(
            kind_for("NUMBER(10,0)"),
            ColumnKind::Integer(IntegerKind {
                width: IntegerWidth::W64,
                signed: true
            })
        );
        assert_eq!(
            kind_for("NUMBER(38,0)"),
            ColumnKind::Decimal {
                precision: Some(38),
                scale: Some(0)
            }
        );
        assert_eq!(
            kind_for("NUMBER"),
            ColumnKind::Decimal {
                precision: None,
                scale: None
            }
        );
        assert_eq!(
            kind_for("DATE"),
            ColumnKind::Timestamp {
                fractional_digits: Some(0),
                zone: TemporalZone::Naive
            }
        );
        assert_eq!(
            kind_for("TIMESTAMP(9) WITH LOCAL TIME ZONE"),
            ColumnKind::Timestamp {
                fractional_digits: Some(9),
                zone: TemporalZone::Offset
            }
        );
        assert_eq!(kind_for("INTERVAL DAY(2) TO SECOND(6)"), ColumnKind::Interval);
        assert_eq!(kind_for("BINARY_FLOAT"), ColumnKind::Float(FloatWidth::F32));
        assert_eq!(kind_for("ADDRESS_T"), ColumnKind::Other);
    }

    #[test]
    fn typed_types_are_checked_word_by_word() {
        assert_eq!(
            oracle_type_text("VARCHAR2(255 CHAR)").as_deref(),
            Some("VARCHAR2(255 CHAR)")
        );
        assert_eq!(
            oracle_type_text("INTERVAL DAY(2) TO SECOND(6)").as_deref(),
            Some("INTERVAL DAY(2) TO SECOND(6)")
        );
        assert_eq!(oracle_type_text("HR.ADDRESS_T").as_deref(), Some("HR.ADDRESS_T"));
        assert_eq!(oracle_type_text("VARCHAR2(10); DROP TABLE t"), None);
        assert_eq!(oracle_type_text("NUMBER(10) NOT NULL"), None);
        assert_eq!(oracle_type_text("VARCHAR2(10"), None);
    }
}
