//! Structure changes on Oracle. DDL commits implicitly, one action per
//! statement where the grammar asks for it, and a column is modified in
//! place rather than restated whole, so attributes the model does not
//! carry survive a change beside them.

use tablepro_core::ddl::ddl_sql::{column_list, default_sql, foreign_key_sql, index_keys_sql};
use tablepro_core::ddl::{
    BuildDdlError, CatalogCapabilities, ColumnCapabilities, ColumnDefinition, DdlCapabilities, DdlDialect,
    DdlOperation, DdlPlan, DraftColumn, DropTableOptions, DroppableObject, IdentityStyle, Permission,
    ReferentialAction, RefusalReason, TableChanges, TableDefinition, TableDraft,
};
use tablepro_core::dialect::SqlDialect;
use tablepro_core::meta::{IndexInfo, TableRef};

use crate::dialect::{OracleDialect, quote};

static CAPABILITIES: DdlCapabilities = DdlCapabilities {
    create_table: true,
    rename_table: true,
    add_column: true,
    drop_column: true,
    rename_column: true,
    alter_column_type: true,
    alter_column_nullability: true,
    alter_column_default: true,
    alter_primary_key: true,
    alter_auto_increment: true,
    auto_increment_outside_primary_key: true,
    create_index: true,
    drop_index: true,
    expression_index_keys: true,
    descending_index_keys: true,
    // Oracle has function-based indexes instead of partial ones.
    partial_indexes: false,
    add_foreign_key: true,
    drop_foreign_key: true,
    column_comments: true,
    drop_table_cascade: true,
    column_defaults: true,
    required_columns: true,
    declared_column_order: true,
    column_collations: false,
    table_options: false,
};

const TYPE_SUGGESTIONS: &[&str] = &[
    "NUMBER",
    "NUMBER(10)",
    "NUMBER(10,2)",
    "VARCHAR2(255 CHAR)",
    "NVARCHAR2(255)",
    "CHAR(1 CHAR)",
    "DATE",
    "TIMESTAMP",
    "TIMESTAMP WITH TIME ZONE",
    "BINARY_DOUBLE",
    "BINARY_FLOAT",
    "CLOB",
    "NCLOB",
    "BLOB",
    "RAW(16)",
    "INTERVAL DAY TO SECOND",
    "INTERVAL YEAR TO MONTH",
    "JSON",
];

const TYPE_SUGGESTIONS_23: &[&str] = &[
    "NUMBER",
    "NUMBER(10)",
    "NUMBER(10,2)",
    "VARCHAR2(255 CHAR)",
    "NVARCHAR2(255)",
    "CHAR(1 CHAR)",
    "DATE",
    "TIMESTAMP",
    "TIMESTAMP WITH TIME ZONE",
    "BOOLEAN",
    "BINARY_DOUBLE",
    "BINARY_FLOAT",
    "CLOB",
    "NCLOB",
    "BLOB",
    "RAW(16)",
    "INTERVAL DAY TO SECOND",
    "INTERVAL YEAR TO MONTH",
    "JSON",
];

/// Oracle's own schemas, which are never offered for a drop.
pub(crate) fn is_system_schema(name: &str) -> bool {
    const SYSTEM: &[&str] = &[
        "SYS",
        "SYSTEM",
        "OUTLN",
        "DBSNMP",
        "APPQOSSYS",
        "AUDSYS",
        "CTXSYS",
        "DIP",
        "DVSYS",
        "DVF",
        "EXFSYS",
        "GGSYS",
        "GSMADMIN_INTERNAL",
        "MDDATA",
        "MDSYS",
        "OLAPSYS",
        "ORACLE_OCM",
        "ORDDATA",
        "ORDPLUGINS",
        "ORDSYS",
        "REMOTE_SCHEDULER_AGENT",
        "SI_INFORMTN_SCHEMA",
        "SPATIAL_CSW_ADMIN_USR",
        "SPATIAL_WFS_ADMIN_USR",
        "SYSBACKUP",
        "SYSDG",
        "SYSKM",
        "SYSRAC",
        "WMSYS",
        "XDB",
        "XS$NULL",
        "ANONYMOUS",
    ];
    let upper = name.to_ascii_uppercase();
    SYSTEM.contains(&upper.as_str())
        || upper.starts_with("APEX_")
        || upper.starts_with("FLOWS_")
        || upper.starts_with("C##")
}

impl DdlDialect for OracleDialect {
    fn capabilities(&self) -> &DdlCapabilities {
        &CAPABILITIES
    }

    fn sql_dialect(&self) -> &dyn SqlDialect {
        self
    }

    fn column_capabilities(&self, table: &TableDefinition, column: &ColumnDefinition) -> ColumnCapabilities {
        let mut permissions = ColumnCapabilities::standard(&CAPABILITIES, table, column);
        // A virtual column's type is its expression's; MODIFY would
        // have to restate the expression to change either.
        if column.attributes.generated.is_some() {
            let generated = || Permission::Refused(RefusalReason::GeneratedColumn);
            permissions.alter_type = permissions.alter_type.and(generated);
            permissions.alter_default = permissions.alter_default.and(generated);
        }
        permissions
    }

    /// An index a constraint owns goes only with the constraint. The
    /// catalogue read gives a plain index its CREATE statement and a
    /// constraint's index none, which is how the two are told apart.
    fn index_removal(&self, _table: &TableDefinition, index: &IndexInfo) -> Permission {
        Permission::unless(
            !index.primary && (index.definition.is_some() || !index.unique),
            RefusalReason::EngineUnsupported,
        )
    }

    fn type_suggestions(&self) -> &'static [&'static str] {
        if self.major_version() >= 23 {
            TYPE_SUGGESTIONS_23
        } else {
            TYPE_SUGGESTIONS
        }
    }

    fn default_column_type(&self) -> &'static str {
        "VARCHAR2(255 CHAR)"
    }

    /// Oracle foreign keys take no ON UPDATE action, and ON DELETE
    /// only these three.
    fn referential_actions(&self) -> &'static [ReferentialAction] {
        &[
            ReferentialAction::NoAction,
            ReferentialAction::Cascade,
            ReferentialAction::SetNull,
        ]
    }

    fn plan_create_table(&self, draft: &TableDraft) -> Result<DdlPlan, BuildDdlError> {
        draft.check_create(self)?;
        let table = TableRef::new(draft.table.schema.clone(), draft.table.name.trim());
        let mut definitions = draft
            .columns
            .iter()
            .map(|column| self.column_definition(column))
            .collect::<Result<Vec<_>, _>>()?;
        let key: Vec<String> = draft.primary_key().into_iter().map(str::to_owned).collect();
        if !key.is_empty() {
            definitions.push(format!("PRIMARY KEY ({})", column_list(self, &key)));
        }
        definitions.extend(draft.foreign_keys.iter().map(|key| foreign_key_sql(self, &table, key)));
        let qualified = self.qualify(&table);
        let mut statements = vec![format!(
            "CREATE TABLE {qualified} (\n  {}\n)",
            definitions.join(",\n  ")
        )];
        statements.extend(
            draft
                .indexes
                .iter()
                .filter(|index| !index.primary)
                .map(|index| self.create_index(&table, index)),
        );
        for column in &draft.columns {
            if let Some(comment) = column.comment_text() {
                statements.push(self.comment_on(&qualified, &column.name, Some(comment)));
            }
        }
        Ok(DdlPlan::from_sql(statements))
    }

    fn plan_alter_table(&self, original: &TableDefinition, changes: &TableChanges) -> Result<DdlPlan, BuildDdlError> {
        changes.check(self, original)?;
        let mut statements = Vec::new();
        let before = self.qualify(&original.table);
        for key in &changes.dropped_foreign_keys {
            statements.push(format!("ALTER TABLE {before} DROP CONSTRAINT {}", quote(&key.name)));
        }
        for index in &changes.dropped_indexes {
            statements.push(format!(
                "DROP INDEX {}",
                self.qualify(&TableRef::new(original.table.schema.clone(), index.name.clone()))
            ));
        }
        if let Some(name) = &changes.renamed_table {
            statements.push(format!("ALTER TABLE {before} RENAME TO {}", quote(name)));
        }
        let table = changes.target(&original.table);
        let qualified = self.qualify(&table);
        let alter = |action: String| format!("ALTER TABLE {qualified} {action}");
        for column in &changes.dropped_columns {
            statements.push(alter(format!("DROP COLUMN {}", quote(column.name()))));
        }
        for rename in changes.ordered_renames(original) {
            statements.push(alter(format!(
                "RENAME COLUMN {} TO {}",
                quote(&rename.from),
                quote(&rename.to)
            )));
        }
        for alteration in &changes.altered_columns {
            statements.extend(self.alter_column(&qualified, alteration)?);
        }
        for column in &changes.added_columns {
            statements.push(alter(format!("ADD ({})", self.column_definition(column)?)));
            if let Some(comment) = column.comment_text() {
                statements.push(self.comment_on(&qualified, &column.name, Some(comment)));
            }
        }
        if let Some(change) = &changes.primary_key {
            if let Some(name) = changes.dropped_primary_key_name()? {
                statements.push(alter(format!("DROP CONSTRAINT {}", quote(name))));
            }
            if !change.to.is_empty() {
                statements.push(alter(format!("ADD PRIMARY KEY ({})", column_list(self, &change.to))));
            }
        }
        statements.extend(
            changes
                .added_indexes
                .iter()
                .map(|index| self.create_index(&table, index)),
        );
        for key in &changes.added_foreign_keys {
            statements.push(alter(format!("ADD {}", foreign_key_sql(self, &table, key))));
        }
        DdlPlan::for_changes(changes, statements)
    }

    fn plan_drop_table(&self, table: &TableRef, options: DropTableOptions) -> Result<DdlPlan, BuildDdlError> {
        if options.if_exists && self.major_version() < 23 {
            return Err(BuildDdlError::Unsupported(DdlOperation::DropTable));
        }
        let if_exists = if options.if_exists { "IF EXISTS " } else { "" };
        let cascade = if options.cascade { " CASCADE CONSTRAINTS" } else { "" };
        Ok(DdlPlan::from_sql([format!(
            "DROP TABLE {if_exists}{}{cascade}",
            self.qualify(table)
        )]))
    }

    fn plan_drop_object(
        &self,
        object: DroppableObject,
        name: &TableRef,
        options: DropTableOptions,
    ) -> Result<DdlPlan, BuildDdlError> {
        let capabilities = self.catalog_capabilities();
        if !capabilities.drops(object) {
            return Err(BuildDdlError::Unsupported(object.operation()));
        }
        if options.if_exists && self.major_version() < 23 {
            return Err(BuildDdlError::Unsupported(object.operation()));
        }
        let if_exists = if options.if_exists { "IF EXISTS " } else { "" };
        // Only a view takes CASCADE CONSTRAINTS and only a type FORCE;
        // the rest have no dependent clause to drop with.
        let cascade = match (options.cascade, object) {
            (true, DroppableObject::View) => " CASCADE CONSTRAINTS",
            (true, DroppableObject::Type) => " FORCE",
            _ => "",
        };
        // A public synonym or link is dropped as PUBLIC, and a private
        // link by its bare name: Oracle qualifies neither with a schema.
        let public = name.schema.as_deref() == Some("PUBLIC");
        let (keyword, qualified) = match (object, public) {
            (DroppableObject::Synonym, true) => ("PUBLIC SYNONYM", quote(&name.name)),
            (DroppableObject::DbLink, true) => ("PUBLIC DATABASE LINK", quote(&name.name)),
            (DroppableObject::DbLink, false) => ("DATABASE LINK", quote(&name.name)),
            _ => (object.keyword(), self.qualify(name)),
        };
        Ok(DdlPlan::from_sql([format!(
            "DROP {keyword} {if_exists}{qualified}{cascade}"
        )]))
    }

    /// The server's own CREATE TABLE where DBMS_METADATA gave one,
    /// then the plain indexes it leaves out.
    fn create_table_script(&self, definition: &TableDefinition) -> Result<DdlPlan, BuildDdlError> {
        let Some(source) = &definition.source else {
            let draft = TableDraft::from_definition(definition);
            return self.plan_create_table(&draft);
        };
        let mut statements = vec![source.create_statement.trim().trim_end_matches(';').trim().to_owned()];
        statements.extend(
            definition
                .indexes
                .iter()
                .filter(|index| !index.primary)
                .filter_map(|index| index.definition.clone()),
        );
        Ok(DdlPlan::from_sql(statements))
    }

    fn catalog_capabilities(&self) -> CatalogCapabilities {
        CatalogCapabilities {
            truncate_table: true,
            // TRUNCATE ... CASCADE empties the referencing tables too.
            truncate_cascade: true,
            truncate_restart_identity: false,
            truncate_refused_when_referenced: true,
            drop_view: true,
            drop_materialized_view: true,
            drop_sequence: true,
            // Each drops by its qualified name alone; a public synonym
            // or link and a type's dependents are worded in the plan.
            drop_definition_objects: true,
            drop_object_cascade: true,
            // A schema is a user, made with a password and quotas the
            // dialog does not collect; a database is not made from here.
            ..CatalogCapabilities::default()
        }
    }

    fn protects_schema(&self, name: &str) -> bool {
        is_system_schema(name)
    }
}

impl OracleDialect {
    fn create_index(&self, table: &TableRef, index: &IndexInfo) -> String {
        let unique = if index.unique { "UNIQUE " } else { "" };
        format!(
            "CREATE {unique}INDEX {} ON {} ({})",
            self.qualify(&TableRef::new(table.schema.clone(), index.name.clone())),
            self.qualify(table),
            index_keys_sql(self, index)
        )
    }

    fn comment_on(&self, qualified_table: &str, column: &str, comment: Option<&str>) -> String {
        let target = format!("{qualified_table}.{}", quote(column));
        match comment {
            Some(comment) => format!("COMMENT ON COLUMN {target} IS {}", crate::dialect::quote_text(comment)),
            None => format!("COMMENT ON COLUMN {target} IS ''"),
        }
    }

    /// A column as CREATE TABLE or ADD declares it.
    fn column_definition(&self, column: &DraftColumn) -> Result<String, BuildDdlError> {
        let resolved = column.column_type.resolve(self, &column.name)?;
        let attributes = column.original.as_ref().map(|original| &original.attributes);
        let mut parts = vec![quote(&column.name), resolved.sql];
        if let Some(generated) = attributes.and_then(|attributes| attributes.generated.as_ref()) {
            parts.push(format!(
                "GENERATED ALWAYS AS ({}) VIRTUAL",
                generated.expression.as_sql()
            ));
        } else if column.auto_increment {
            parts.push(identity_clause(attributes.map(|attributes| attributes.identity)).to_owned());
        } else if let Some(default) = default_sql(self, &column.name, &column.default, &resolved.column_type)? {
            parts.push(format!("DEFAULT {default}"));
        }
        // An identity column is NOT NULL by construction, and a
        // virtual column takes its nullability from its expression.
        let generated = attributes.is_some_and(|attributes| attributes.generated.is_some());
        if !column.nullable && !column.auto_increment && !generated {
            parts.push("NOT NULL".to_owned());
        }
        Ok(parts.join(" "))
    }

    fn alter_column(
        &self,
        qualified: &str,
        alteration: &tablepro_core::ddl::ColumnAlteration,
    ) -> Result<Vec<String>, BuildDdlError> {
        let draft = &alteration.draft;
        let changed = alteration.changed;
        let name = quote(&draft.name);
        let mut statements = Vec::new();
        let mut modify = Vec::new();
        if changed.column_type {
            modify.push(draft.column_type.resolve(self, &draft.name)?.sql);
        }
        if changed.default {
            let column_type = draft.column_type.column_type(self, &draft.name)?;
            match default_sql(self, &draft.name, &draft.default, &column_type)? {
                Some(default) => modify.push(format!("DEFAULT {default}")),
                None => modify.push("DEFAULT NULL".to_owned()),
            }
        }
        if changed.nullability {
            modify.push(if draft.nullable { "NULL" } else { "NOT NULL" }.to_owned());
        }
        if !modify.is_empty() {
            statements.push(format!("ALTER TABLE {qualified} MODIFY ({name} {})", modify.join(" ")));
        }
        if changed.auto_increment {
            statements.push(match draft.auto_increment {
                true => format!("ALTER TABLE {qualified} MODIFY {name} GENERATED BY DEFAULT AS IDENTITY"),
                false => format!("ALTER TABLE {qualified} MODIFY {name} DROP IDENTITY"),
            });
        }
        if changed.comment {
            statements.push(self.comment_on(qualified, &draft.name, draft.comment_text()));
        }
        Ok(statements)
    }
}

fn identity_clause(style: Option<IdentityStyle>) -> &'static str {
    match style {
        Some(IdentityStyle::GeneratedAlways) => "GENERATED ALWAYS AS IDENTITY",
        _ => "GENERATED BY DEFAULT AS IDENTITY",
    }
}

#[cfg(test)]
mod tests {
    use tablepro_core::ddl::{DraftType, TableChanges};
    use tablepro_core::meta::IndexKey;

    use super::*;

    fn dialect() -> OracleDialect {
        OracleDialect::new(19)
    }

    #[test]
    fn create_table_spells_oracle_columns_key_and_index() {
        let mut draft = TableDraft::new(TableRef::new(Some("HR".to_owned()), "EMPLOYEES"));
        let mut id = DraftColumn::new("ID", DraftType::Typed("NUMBER(10)".to_owned()));
        id.primary_key = true;
        id.nullable = false;
        id.auto_increment = true;
        draft.columns.push(id);
        let mut name = DraftColumn::new("NAME", DraftType::Typed("VARCHAR2(100 CHAR)".to_owned()));
        name.nullable = false;
        draft.columns.push(name);
        draft.indexes.push(IndexInfo {
            name: "EMP_NAME_IX".to_owned(),
            keys: vec![IndexKey::Column {
                name: "NAME".to_owned(),
                descending: false,
            }],
            unique: false,
            primary: false,
            predicate: None,
            definition: None,
        });

        let plan = dialect().plan_create_table(&draft).unwrap();
        let sql = plan.sql();
        assert!(sql[0].contains("CREATE TABLE \"HR\".\"EMPLOYEES\""), "{}", sql[0]);
        assert!(
            sql[0].contains("\"ID\" NUMBER(10) GENERATED BY DEFAULT AS IDENTITY"),
            "{}",
            sql[0]
        );
        assert!(sql[0].contains("\"NAME\" VARCHAR2(100 CHAR) NOT NULL"), "{}", sql[0]);
        assert!(sql[0].contains("PRIMARY KEY (\"ID\")"), "{}", sql[0]);
        assert_eq!(
            sql[1],
            "CREATE INDEX \"HR\".\"EMP_NAME_IX\" ON \"HR\".\"EMPLOYEES\" (\"NAME\")"
        );
    }

    #[test]
    fn alter_table_modifies_in_place() {
        let definition = table_definition();
        let mut changes = TableChanges::default();
        let mut added = DraftColumn::new("EMAIL", DraftType::Typed("VARCHAR2(255 CHAR)".to_owned()));
        added.comment = Some("work email".to_owned());
        changes.added_columns.push(added);

        let plan = dialect().plan_alter_table(&definition, &changes).unwrap();
        assert_eq!(
            plan.sql(),
            [
                "ALTER TABLE \"HR\".\"EMPLOYEES\" ADD (\"EMAIL\" VARCHAR2(255 CHAR))",
                "COMMENT ON COLUMN \"HR\".\"EMPLOYEES\".\"EMAIL\" IS 'work email'",
            ]
        );
    }

    #[test]
    fn drop_table_cascades_constraints_not_rows() {
        let plan = dialect()
            .plan_drop_table(
                &TableRef::new(Some("HR".to_owned()), "EMPLOYEES"),
                DropTableOptions {
                    if_exists: false,
                    cascade: true,
                },
            )
            .unwrap();
        assert_eq!(plan.sql(), ["DROP TABLE \"HR\".\"EMPLOYEES\" CASCADE CONSTRAINTS"]);
        assert!(
            dialect()
                .plan_drop_table(
                    &TableRef::unqualified("T"),
                    DropTableOptions {
                        if_exists: true,
                        cascade: false
                    }
                )
                .is_err(),
            "IF EXISTS before 23c"
        );
    }

    #[test]
    fn definition_objects_drop_by_name_with_public_and_force_wording() {
        let plain = DropTableOptions {
            if_exists: false,
            cascade: false,
        };
        let cascade = DropTableOptions {
            if_exists: false,
            cascade: true,
        };
        let crm = |name: &str| TableRef::new(Some("CRM".to_owned()), name);
        let sql = |object, name: &TableRef, options| {
            dialect()
                .plan_drop_object(object, name, options)
                .unwrap()
                .sql()
                .concat()
        };
        assert_eq!(
            sql(DroppableObject::Package, &crm("BILLING"), plain),
            "DROP PACKAGE \"CRM\".\"BILLING\""
        );
        assert_eq!(
            sql(DroppableObject::PackageBody, &crm("BILLING"), plain),
            "DROP PACKAGE BODY \"CRM\".\"BILLING\""
        );
        assert_eq!(
            sql(DroppableObject::Type, &crm("EMP_T"), cascade),
            "DROP TYPE \"CRM\".\"EMP_T\" FORCE"
        );
        assert_eq!(
            sql(
                DroppableObject::Synonym,
                &TableRef::new(Some("PUBLIC".to_owned()), "EMP"),
                plain
            ),
            "DROP PUBLIC SYNONYM \"EMP\""
        );
        assert_eq!(
            sql(DroppableObject::DbLink, &crm("REMOTE"), plain),
            "DROP DATABASE LINK \"REMOTE\""
        );
        assert_eq!(
            sql(
                DroppableObject::DbLink,
                &TableRef::new(Some("PUBLIC".to_owned()), "REMOTE"),
                plain
            ),
            "DROP PUBLIC DATABASE LINK \"REMOTE\""
        );
        assert_eq!(
            sql(DroppableObject::Trigger, &crm("AUDIT_TRG"), plain),
            "DROP TRIGGER \"CRM\".\"AUDIT_TRG\""
        );
    }

    fn table_definition() -> TableDefinition {
        use tablepro_core::column::{ColumnDefault, ColumnInfo};
        use tablepro_core::ddl::ColumnAttributes;

        TableDefinition {
            table: TableRef::new(Some("HR".to_owned()), "EMPLOYEES"),
            columns: vec![ColumnDefinition::new(
                ColumnInfo {
                    name: "ID".to_owned(),
                    column_type: crate::types::column_type_from_text("NUMBER(10)"),
                    nullable: false,
                    primary_key: true,
                    is_auto_increment: false,
                    is_generated: false,
                    partition_scoped: false,
                    default: ColumnDefault::None,
                    comment: None,
                },
                ColumnAttributes::default(),
            )],
            primary_key: None,
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            inbound_foreign_keys: Vec::new(),
            source: None,
            options: None,
        }
    }
}
