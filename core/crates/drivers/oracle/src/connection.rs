use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tablepro_core::column::{ColumnInfo, ResultColumn};
use tablepro_core::ddl::{CharacterSet, InboundForeignKey, OutboundForeignKey, PrimaryKeyConstraint, TableDefinition};
use tablepro_core::dialect::SqlDialect;
use tablepro_core::dump::{DumpCatalog, DumpScope};
use tablepro_core::meta::{
    EngineRowId, IndexInfo, ObjectDefinition, ObjectInfo, ObjectKind, ObjectScope, RowIdentity, SchemaInfo,
    TableEstimate, TableInfo, TableRef,
};
use tablepro_core::statement::Statement;
use tablepro_core::value::Value;
use tablepro_core::{
    CallOptions, CommitResolution, CommitToken, Connection, DriverError, EditorSession, EditorSessionOptions,
    ForeignKeyInfo, LinkState, LinkWatch, LossPhase, ReadStatement, ResultEvent, ResultSink, RowLimit, ServerInfo,
    ServerNotice, StatementOutcome, StreamSummary, WorkspaceSettings, WriteBatch, WriteKind, WriteReport,
};
use tokio::sync::Mutex;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::catalog;
use crate::dialect::{OracleDialect, quote};
use crate::editor::{OracleEditorSession, strip_terminator};
use crate::protocol::{ConnectConfig, Envelope, OracleClient, decode_cell, encode_parameter, encode_value};
use crate::relay::Relay;
use crate::types::result_column;

const CATALOG_ROW_CAP: u64 = 1_000_000;
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) struct OracleConnection {
    client: Arc<Mutex<OracleClient>>,
    config: ConnectConfig,
    // The SSH relay every session of this connection dials, where
    // the route needs one. Editor sessions hold a clone, so it lives
    // until the last of them goes; `close` stops it outright.
    relay: Option<Arc<Relay>>,
    server: ServerInfo,
    dialect: Arc<OracleDialect>,
    link: LinkWatch,
    settings: WorkspaceSettings,
    current_schema: String,
    // Shared with the keep-alive task, which stops on it.
    closed: Arc<AtomicBool>,
}

impl OracleConnection {
    pub(crate) fn new(
        client: OracleClient,
        config: ConnectConfig,
        relay: Option<Arc<Relay>>,
        server: ServerInfo,
        settings: WorkspaceSettings,
    ) -> Self {
        let current_schema = if client.current_schema.is_empty() {
            config.schema.clone()
        } else {
            client.current_schema.clone()
        };
        let dialect = Arc::new(OracleDialect::new(server.major));
        let connection = Self {
            client: Arc::new(Mutex::new(client)),
            config,
            relay,
            server,
            dialect,
            link: LinkWatch::new(),
            settings,
            current_schema,
            closed: Arc::new(AtomicBool::new(false)),
        };
        connection.spawn_keep_alive();
        connection
    }

    /// The spec's keep-alive: ping the workspace session on the
    /// interval so a firewall or the server's idle limit does not
    /// drop it between calls. A busy session is left alone, since a
    /// statement in flight is traffic enough, and a ping that finds
    /// the session gone marks the link lost the way `probe` does.
    /// Editor sessions are not pinged; each is its own client session
    /// and lives with its tab.
    fn spawn_keep_alive(&self) {
        let interval = self.config.keep_alive_seconds;
        if interval == 0 || tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let client = self.client.clone();
        let link = self.link.clone();
        let closed = self.closed.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(interval));
            // The first tick is immediate; the session just connected.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if closed.load(Ordering::SeqCst) {
                    return;
                }
                let Ok(mut client) = client.try_lock() else {
                    continue;
                };
                if client.is_dead() {
                    link.mark_lost();
                    return;
                }
                let cancel = CancellationToken::new();
                let pinged = client.ping(Some(Duration::from_secs(10)), &cancel).await;
                if matches!(pinged, Err(DriverError::ConnectionLost { .. })) {
                    link.mark_lost();
                    return;
                }
            }
        });
    }

    pub(crate) fn current_schema(&self) -> &str {
        &self.current_schema
    }

    fn ensure_open(&self) -> Result<(), DriverError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(DriverError::ConnectionLost {
                during: LossPhase::Idle,
            });
        }
        Ok(())
    }

    /// A client session of its own, over the same relay the workspace
    /// session dialled. A failure the transport recorded while it
    /// logged in is the one reported, not the closed connection the
    /// client saw.
    async fn connect_client(&self) -> Result<OracleClient, DriverError> {
        if let Some(relay) = &self.relay {
            let _ = relay.take_failure();
        }
        OracleClient::connect(self.config.clone())
            .await
            .map_err(|error| match &self.relay {
                Some(relay) => relay.explain(error),
                None => error,
            })
    }

    fn schema_of(&self, table: &TableRef) -> String {
        table
            .schema
            .clone()
            .filter(|schema| !schema.is_empty())
            .unwrap_or_else(|| self.current_schema.clone())
    }

    /// One statement on the workspace session.
    pub(crate) async fn execute(
        &self,
        sql: &str,
        params: &[Value],
        row_cap: u64,
        options: &CallOptions,
    ) -> Result<Envelope, DriverError> {
        self.ensure_open()?;
        let encoded: Vec<serde_json::Value> = params.iter().map(encode_value).collect();
        let mut client = self.client.lock().await;
        let result = client
            .execute(
                sql,
                (!encoded.is_empty()).then_some(encoded.as_slice()),
                row_cap,
                call_timeout(options),
                options.cancel(),
            )
            .await;
        self.note_result(&result);
        result
    }

    fn note_result(&self, result: &Result<Envelope, DriverError>) {
        match result {
            Ok(envelope) if envelope.session_lost => self.link.mark_lost(),
            Err(DriverError::ConnectionLost { .. }) => self.link.mark_lost(),
            _ => {}
        }
    }

    /// A catalogue read, decoded under the types the client reported.
    pub(crate) async fn query_rows(
        &self,
        sql: &str,
        params: &[Value],
        options: &CallOptions,
    ) -> Result<Vec<Vec<Value>>, DriverError> {
        let envelope = self.execute(sql, params, CATALOG_ROW_CAP, options).await?;
        Ok(decode_rows(envelope.rows, &envelope.column_type_names))
    }

    async fn columns_of(
        &self,
        schema: &str,
        table: &str,
        options: &CallOptions,
    ) -> Result<Vec<tablepro_core::ddl::ColumnDefinition>, DriverError> {
        let params = text_params(&[schema, table]);
        let pk_rows = self.query_rows(catalog::PRIMARY_KEY_SQL, &params, options).await?;
        let (_, pk_columns) = catalog::primary_key_columns(&pk_rows);
        let rows = self.query_rows(catalog::COLUMNS_SQL, &params, options).await?;
        Ok(catalog::map_columns(rows, &pk_columns))
    }

    async fn column_infos(
        &self,
        schema: &str,
        table: &str,
        cache: &mut HashMap<(String, String), Vec<ColumnInfo>>,
        options: &CallOptions,
    ) -> Vec<ColumnInfo> {
        let key = (schema.to_owned(), table.to_owned());
        if let Some(columns) = cache.get(&key) {
            return columns.clone();
        }
        let columns: Vec<ColumnInfo> = self
            .columns_of(schema, table, options)
            .await
            .map(|columns| columns.into_iter().map(|column| column.info).collect())
            .unwrap_or_default();
        cache.insert(key, columns.clone());
        columns
    }

    async fn outbound_keys(
        &self,
        table: &TableRef,
        options: &CallOptions,
    ) -> Result<Vec<OutboundForeignKey>, DriverError> {
        let schema = self.schema_of(table);
        let rows = self
            .query_rows(
                catalog::FOREIGN_KEYS_SQL,
                &text_params(&[&schema, &table.name]),
                options,
            )
            .await?;
        let keys = catalog::map_foreign_keys(rows);
        let own = self
            .column_infos(&schema, &table.name, &mut HashMap::new(), options)
            .await;
        let mut cache = HashMap::new();
        let mut outbound = Vec::with_capacity(keys.len());
        for key in keys {
            let parent_schema = key.ref_schema.clone().unwrap_or_else(|| schema.clone());
            let parent = self
                .column_infos(&parent_schema, &key.ref_table, &mut cache, options)
                .await;
            let alike = key.columns.iter().zip(&key.ref_columns).all(|(child, parent_column)| {
                catalog::compares_alike(
                    own.iter().find(|column| &column.name == child),
                    parent.iter().find(|column| &column.name == parent_column),
                )
            });
            outbound.push(OutboundForeignKey {
                key,
                parent_compares_alike: alike,
            });
        }
        Ok(outbound)
    }

    async fn inbound_keys(
        &self,
        table: &TableRef,
        options: &CallOptions,
    ) -> Result<Vec<InboundForeignKey>, DriverError> {
        let schema = self.schema_of(table);
        let rows = self
            .query_rows(
                catalog::INBOUND_FOREIGN_KEYS_SQL,
                &text_params(&[&schema, &table.name]),
                options,
            )
            .await?;
        let mut keys = catalog::map_inbound_foreign_keys(rows);
        let own = self
            .column_infos(&schema, &table.name, &mut HashMap::new(), options)
            .await;
        let mut cache = HashMap::new();
        for key in &mut keys {
            let child_schema = key.table.schema.clone().unwrap_or_else(|| schema.clone());
            let child = self
                .column_infos(&child_schema, &key.table.name, &mut cache, options)
                .await;
            key.child_compares_alike =
                key.columns
                    .iter()
                    .zip(&key.referenced_columns)
                    .all(|(child_column, referenced)| {
                        catalog::compares_alike(
                            child.iter().find(|column| &column.name == child_column),
                            own.iter().find(|column| &column.name == referenced),
                        )
                    });
        }
        Ok(keys)
    }

    async fn get_ddl(
        &self,
        object_type: &str,
        name: &str,
        schema: &str,
        options: &CallOptions,
    ) -> Result<Option<String>, DriverError> {
        let rows = self
            .query_rows(
                catalog::GET_DDL_SQL,
                &text_params(&[object_type, name, schema]),
                options,
            )
            .await?;
        Ok(rows
            .first()
            .and_then(|row| catalog::text_at(row, 0))
            .map(|sql| sql.trim().trim_end_matches(';').trim().to_owned())
            .filter(|sql| !sql.is_empty()))
    }
}

#[async_trait]
impl Connection for OracleConnection {
    fn server_info(&self) -> &ServerInfo {
        &self.server
    }
    fn dialect(&self) -> Arc<dyn SqlDialect> {
        self.dialect.clone()
    }
    fn read_only(&self) -> bool {
        self.settings.read_only
    }
    fn link_state(&self) -> LinkState {
        self.link.state()
    }
    fn lost(&self) -> WaitForCancellationFutureOwned {
        self.link.lost()
    }

    async fn probe(&self, options: CallOptions) -> Result<(), DriverError> {
        self.ensure_open()?;
        // A busy workspace session is not a dead server: probe on a
        // session of its own rather than queue behind a long call.
        match self.client.try_lock() {
            Ok(mut client) => {
                let result = client.ping(call_timeout(&options), options.cancel()).await;
                if matches!(result, Err(DriverError::ConnectionLost { .. })) {
                    self.link.mark_lost();
                }
                result
            }
            Err(_) => {
                let mut client = self.connect_client().await?;
                let result = client.ping(call_timeout(&options), options.cancel()).await;
                client.close().await;
                result
            }
        }
    }

    async fn list_schemas(&self, options: CallOptions) -> Result<Vec<SchemaInfo>, DriverError> {
        let rows = self.query_rows(catalog::SCHEMAS_SQL, &[], &options).await?;
        Ok(catalog::map_schemas(rows, &self.current_schema))
    }

    // Oracle lays databases out as schemas, so the database picker lists the schemas themselves;
    // without this the picker answered "unsupported" on a connected Oracle session.
    async fn list_databases(&self, options: CallOptions) -> Result<Vec<SchemaInfo>, DriverError> {
        self.list_schemas(options).await
    }

    async fn list_objects(&self, scope: &ObjectScope, options: CallOptions) -> Result<Vec<ObjectInfo>, DriverError> {
        let schema = match scope {
            ObjectScope::DefaultSchema => Some(self.current_schema.as_str()),
            ObjectScope::Schema(schema) => Some(schema.as_str()),
            ObjectScope::AllSchemas => None,
        };
        let (sql, params) = catalog::objects_query(schema);
        let rows = self.query_rows(&sql, &params, &options).await?;
        let mut objects = catalog::map_objects(rows);
        // A scoped read also carries each package's routines and types,
        // so the tree opens a package into what it declares. An
        // all-schemas read leaves them out: the dictionary's packages
        // alone declare tens of thousands. A member read that fails
        // leaves the objects themselves standing.
        if let Some(schema) = schema {
            let params = text_params(&[schema]);
            if let Ok(rows) = self.query_rows(catalog::PACKAGE_ROUTINES_SQL, &params, &options).await {
                objects.extend(catalog::map_package_routines(rows));
            }
            if let Ok(rows) = self.query_rows(catalog::PACKAGE_TYPES_SQL, &params, &options).await {
                objects.extend(catalog::map_package_types(rows));
            }
        }
        Ok(objects)
    }

    async fn fetch_columns(&self, table: &TableRef, options: CallOptions) -> Result<Vec<ColumnInfo>, DriverError> {
        let schema = self.schema_of(table);
        Ok(self
            .columns_of(&schema, &table.name, &options)
            .await?
            .into_iter()
            .map(|column| column.info)
            .collect())
    }

    async fn fetch_indexes(&self, table: &TableRef, options: CallOptions) -> Result<Vec<IndexInfo>, DriverError> {
        let schema = self.schema_of(table);
        let rows = self
            .query_rows(catalog::INDEXES_SQL, &text_params(&[&schema, &table.name]), &options)
            .await?;
        Ok(catalog::map_indexes(rows).into_iter().map(|index| index.info).collect())
    }

    async fn fetch_foreign_keys(
        &self,
        table: &TableRef,
        options: CallOptions,
    ) -> Result<Vec<ForeignKeyInfo>, DriverError> {
        let schema = self.schema_of(table);
        let rows = self
            .query_rows(
                catalog::FOREIGN_KEYS_SQL,
                &text_params(&[&schema, &table.name]),
                &options,
            )
            .await?;
        Ok(catalog::map_foreign_keys(rows))
    }

    async fn fetch_outbound_foreign_keys(
        &self,
        table: &TableRef,
        options: CallOptions,
    ) -> Result<Vec<OutboundForeignKey>, DriverError> {
        self.outbound_keys(table, &options).await
    }

    async fn fetch_inbound_foreign_keys(
        &self,
        table: &TableRef,
        options: CallOptions,
    ) -> Result<Vec<InboundForeignKey>, DriverError> {
        self.inbound_keys(table, &options).await
    }

    async fn fetch_table_definition(
        &self,
        table: &TableRef,
        options: CallOptions,
    ) -> Result<TableDefinition, DriverError> {
        let schema = self.schema_of(table);
        let params = text_params(&[&schema, &table.name]);
        let pk_rows = self.query_rows(catalog::PRIMARY_KEY_SQL, &params, &options).await?;
        let (pk_name, pk_columns) = catalog::primary_key_columns(&pk_rows);
        let column_rows = self.query_rows(catalog::COLUMNS_SQL, &params, &options).await?;
        let columns = catalog::map_columns(column_rows, &pk_columns);
        let index_rows = self.query_rows(catalog::INDEXES_SQL, &params, &options).await?;
        let mut indexes = catalog::map_indexes(index_rows);
        if indexes.iter().any(|index| !index.constraint_owned) {
            // A plain index's own CREATE statement; a constraint's
            // index keeps none, which is how index_removal tells them
            // apart. A failure here leaves the definitions empty.
            if let Ok(ddl_rows) = self.query_rows(catalog::INDEX_DDL_SQL, &params, &options).await {
                let definitions: HashMap<String, String> = ddl_rows
                    .iter()
                    .filter_map(|row| Some((catalog::text_at(row, 0)?, catalog::text_at(row, 1)?)))
                    .map(|(name, sql)| (name, sql.trim().trim_end_matches(';').trim().to_owned()))
                    .collect();
                for index in &mut indexes {
                    if !index.constraint_owned {
                        index.info.definition = definitions.get(&index.info.name).cloned();
                    }
                }
            }
        }
        let foreign_keys = self.fetch_foreign_keys(table, options.clone()).await?;
        let inbound_foreign_keys = self.inbound_keys(table, &options).await?;
        let source = self
            .get_ddl("TABLE", &table.name, &schema, &options)
            .await
            .ok()
            .flatten()
            .map(|create_statement| tablepro_core::ddl::TableSource {
                create_statement,
                dependents: Vec::new(),
            });
        Ok(TableDefinition {
            table: TableRef::new(Some(schema), table.name.clone()),
            columns,
            primary_key: (!pk_columns.is_empty()).then_some(PrimaryKeyConstraint {
                name: pk_name,
                columns: pk_columns,
            }),
            indexes: indexes.into_iter().map(|index| index.info).collect(),
            foreign_keys,
            inbound_foreign_keys,
            source,
            options: None,
        })
    }

    async fn fetch_character_sets(&self, options: CallOptions) -> Result<Vec<CharacterSet>, DriverError> {
        let rows = self.query_rows(catalog::CHARSET_SQL, &[], &options).await?;
        let collations: Vec<String> = self
            .query_rows(catalog::COLLATIONS_SQL, &[], &options)
            .await
            .map(|rows| rows.iter().filter_map(|row| catalog::text_at(row, 0)).collect())
            .unwrap_or_default();
        let mut collations = collations;
        if !collations.iter().any(|collation| collation == "BINARY") {
            collations.insert(0, "BINARY".to_owned());
        }
        Ok(rows
            .iter()
            .filter_map(|row| catalog::text_at(row, 1))
            .map(|name| CharacterSet {
                name,
                default_collation: "BINARY".to_owned(),
                collations: collations.clone(),
            })
            .collect())
    }

    async fn fetch_object_definition(
        &self,
        object: &ObjectInfo,
        options: CallOptions,
    ) -> Result<Option<ObjectDefinition>, DriverError> {
        let schema = object
            .schema
            .clone()
            .filter(|schema| !schema.is_empty())
            .unwrap_or_else(|| self.current_schema.clone());
        // A package member's definition is the package specification
        // that declares it; the member has no source of its own.
        let member_of = match object.kind {
            ObjectKind::Function | ObjectKind::Procedure | ObjectKind::Type => object.parent_table.as_deref(),
            _ => None,
        };
        let (metadata_type, name) = match (object.kind, member_of) {
            (_, Some(package)) => ("PACKAGE", package),
            (ObjectKind::Table | ObjectKind::PartitionedTable, _) => ("TABLE", object.name.as_str()),
            (ObjectKind::View, _) => ("VIEW", object.name.as_str()),
            (ObjectKind::MaterializedView, _) => ("MATERIALIZED_VIEW", object.name.as_str()),
            (ObjectKind::Sequence, _) => ("SEQUENCE", object.name.as_str()),
            (ObjectKind::Function, _) => ("FUNCTION", object.name.as_str()),
            (ObjectKind::Procedure, _) => ("PROCEDURE", object.name.as_str()),
            (ObjectKind::Trigger, _) => ("TRIGGER", object.name.as_str()),
            (ObjectKind::Package, _) => ("PACKAGE", object.name.as_str()),
            (ObjectKind::PackageBody, _) => ("PACKAGE_BODY", object.name.as_str()),
            (ObjectKind::Type, _) => ("TYPE", object.name.as_str()),
            (ObjectKind::TypeBody, _) => ("TYPE_BODY", object.name.as_str()),
            (ObjectKind::Synonym, _) => ("SYNONYM", object.name.as_str()),
            (ObjectKind::DbLink, _) => ("DB_LINK", object.name.as_str()),
            _ => return Ok(None),
        };
        if let Ok(Some(sql)) = self.get_ddl(metadata_type, name, &schema, &options).await {
            return Ok(Some(ObjectDefinition {
                sql,
                database: None,
                refusal: None,
            }));
        }
        let sql = self.object_definition_fallback(object, &schema, &options).await?;
        Ok(sql.map(|sql| ObjectDefinition {
            sql,
            database: None,
            refusal: None,
        }))
    }

    async fn read_dump_catalog(&self, scope: &DumpScope, options: CallOptions) -> Result<DumpCatalog, DriverError> {
        crate::dump::read_dump_catalog(self, scope, &options).await
    }

    async fn row_identity(&self, table: &TableRef, options: CallOptions) -> Result<RowIdentity, DriverError> {
        let schema = self.schema_of(table);
        let params = text_params(&[&schema, &table.name]);
        let pk_rows = self.query_rows(catalog::PRIMARY_KEY_SQL, &params, &options).await?;
        let (_, pk_columns) = catalog::primary_key_columns(&pk_rows);
        if !pk_columns.is_empty() {
            return Ok(RowIdentity::UniqueKey { columns: pk_columns });
        }
        let columns = self.columns_of(&schema, &table.name, &options).await?;
        let index_rows = self.query_rows(catalog::INDEXES_SQL, &params, &options).await?;
        for index in catalog::map_indexes(index_rows) {
            if !index.info.can_identify_rows() {
                continue;
            }
            let keys = index.info.key_columns();
            let all_required = keys.iter().all(|key| {
                columns
                    .iter()
                    .find(|column| column.name() == key)
                    .is_some_and(|column| !column.info.nullable)
            });
            if all_required {
                return Ok(RowIdentity::UniqueKey { columns: keys });
            }
        }
        // No key: the ROWID names a row of a table or a materialized
        // view. A view's rows and an external table's have none.
        let type_rows = self.query_rows(catalog::OBJECT_TYPE_SQL, &params, &options).await?;
        let object_type = type_rows.first().and_then(|row| catalog::text_at(row, 0));
        if matches!(object_type.as_deref(), Some("TABLE" | "MATERIALIZED VIEW")) {
            let external = self
                .query_rows(catalog::EXTERNAL_TABLE_SQL, &params, &options)
                .await
                .map(|rows| rows.first().and_then(|row| catalog::i64_at(row, 0)).unwrap_or(0))
                .unwrap_or(0);
            if external == 0 {
                return Ok(RowIdentity::EngineRowId(EngineRowId::SqliteRowid));
            }
        }
        Ok(RowIdentity::Unordered)
    }

    async fn table_estimate(&self, table: &TableRef, options: CallOptions) -> Result<TableEstimate, DriverError> {
        let schema = self.schema_of(table);
        let rows = self
            .query_rows(catalog::ESTIMATE_SQL, &text_params(&[&schema, &table.name]), &options)
            .await?;
        Ok(catalog::map_estimate(rows))
    }

    async fn table_info(&self, table: &TableRef, options: CallOptions) -> Result<TableInfo, DriverError> {
        let schema = self.schema_of(table);
        let params = catalog::table_info_params(&schema, &table.name);
        match self.query_rows(catalog::TABLE_INFO_SQL, &params, &options).await {
            Ok(rows) => Ok(catalog::map_table_info(rows)),
            // Sizes need segment access the login may not have; the
            // comment alone is still worth showing.
            Err(_) => Ok(TableInfo::default()),
        }
    }

    async fn stream_bound(
        &self,
        statement: &Statement,
        limit: RowLimit,
        sink: &mut dyn ResultSink,
        options: CallOptions,
    ) -> Result<(), DriverError> {
        self.ensure_open()?;
        let params: Vec<serde_json::Value> = statement.params().iter().map(encode_parameter).collect();
        let mut client = self.client.lock().await;
        let result = stream_cursor(
            &mut client,
            statement.sql(),
            &params,
            Some(limit.get()),
            sink,
            call_timeout(&options),
            options.cancel(),
        )
        .await;
        if matches!(result, Err(DriverError::ConnectionLost { .. })) || client.is_dead() {
            self.link.mark_lost();
        }
        result.map(|_| ())
    }

    async fn count_rows(&self, statement: &Statement, options: CallOptions) -> Result<u64, DriverError> {
        self.ensure_open()?;
        let params: Vec<serde_json::Value> = statement.params().iter().map(encode_parameter).collect();
        let envelope = {
            let mut client = self.client.lock().await;
            let result = client
                .execute(
                    statement.sql(),
                    (!params.is_empty()).then_some(params.as_slice()),
                    1,
                    call_timeout(&options),
                    options.cancel(),
                )
                .await;
            self.note_result(&result);
            result?
        };
        let rows = decode_rows(envelope.rows, &envelope.column_type_names);
        rows.first()
            .and_then(|row| catalog::i64_at(row, 0))
            .and_then(|count| u64::try_from(count).ok())
            .ok_or_else(|| DriverError::Protocol("Oracle count returned no integer".to_owned()))
    }

    async fn stream_read(
        &self,
        read: &ReadStatement,
        sink: Box<dyn ResultSink>,
        options: CallOptions,
    ) -> Result<StreamSummary, DriverError> {
        self.ensure_open()?;
        let (sql, params) = match read {
            ReadStatement::Generated(statement) => (
                statement.sql().to_owned(),
                statement.params().iter().map(encode_parameter).collect::<Vec<_>>(),
            ),
            ReadStatement::User(sql) => (strip_terminator(sql.as_str()), Vec::new()),
        };
        // An export can take minutes, so it runs on a session of its
        // own, held read-only for its whole length.
        let mut client = self.connect_client().await?;
        let mut sink = sink;
        let read_only = self.config.read_only;
        let outcome = async {
            // A read-only spec's session already opened the read-only
            // transaction on connect, and SET TRANSACTION must be a
            // transaction's first statement, so setting it again
            // would fail the export it protects.
            if !read_only {
                client
                    .execute(
                        "SET TRANSACTION READ ONLY",
                        None,
                        0,
                        call_timeout(&options),
                        options.cancel(),
                    )
                    .await?;
            }
            let rows = stream_cursor(
                &mut client,
                &sql,
                &params,
                None,
                sink.as_mut(),
                call_timeout(&options),
                options.cancel(),
            )
            .await?;
            let _ = client
                .execute("ROLLBACK", None, 0, Some(DEFAULT_TIMEOUT), &CancellationToken::new())
                .await;
            Ok::<u64, DriverError>(rows)
        }
        .await;
        client.close().await;
        outcome.map(StreamSummary::new)
    }

    async fn write_batch(&self, batch: &WriteBatch, options: CallOptions) -> Result<WriteReport, DriverError> {
        batch.precheck(self.settings.read_only)?;
        self.ensure_open()?;
        let mut client = self.client.lock().await;
        let result = run_write_batch(&mut client, batch, &options).await;
        if client.is_dead() {
            self.link.mark_lost();
        }
        result
    }

    async fn resolve_commit(
        &self,
        _token: &CommitToken,
        _options: CallOptions,
    ) -> Result<CommitResolution, DriverError> {
        Ok(CommitResolution::Unresolvable)
    }

    async fn open_editor_session(
        &self,
        options: EditorSessionOptions,
        cancel: CancellationToken,
    ) -> Result<Arc<dyn EditorSession>, DriverError> {
        self.ensure_open()?;
        let client = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DriverError::Cancelled),
            client = self.connect_client() => client?,
        };
        let mut client = client;
        let mut current_schema = if client.current_schema.is_empty() {
            self.current_schema.clone()
        } else {
            client.current_schema.clone()
        };
        if let Some(schema) = options.database.as_deref().filter(|schema| !schema.is_empty()) {
            let sql = format!("ALTER SESSION SET CURRENT_SCHEMA = {}", quote(schema));
            client.execute(&sql, None, 0, Some(DEFAULT_TIMEOUT), &cancel).await?;
            current_schema = schema.to_owned();
        }
        Ok(Arc::new(OracleEditorSession::new(
            client,
            self.relay.clone(),
            self.settings.read_only,
            self.config.transaction_control == "auto",
            options.statement_timeout,
            current_schema,
        )))
    }

    async fn close(&self) -> Result<(), DriverError> {
        self.closed.store(true, Ordering::SeqCst);
        if let Ok(mut client) = tokio::time::timeout(Duration::from_secs(5), self.client.lock()).await {
            client.close().await;
        }
        // The relay goes with the connection: its port stops taking
        // sessions, and the streams it carries close.
        if let Some(relay) = &self.relay {
            relay.stop();
        }
        Ok(())
    }
}

impl OracleConnection {
    async fn object_definition_fallback(
        &self,
        object: &ObjectInfo,
        schema: &str,
        options: &CallOptions,
    ) -> Result<Option<String>, DriverError> {
        // A package member falls back to the specification's source,
        // as its definition above does.
        let member_of = match object.kind {
            ObjectKind::Function | ObjectKind::Procedure | ObjectKind::Type => object.parent_table.as_deref(),
            _ => None,
        };
        match object.kind {
            ObjectKind::Function
            | ObjectKind::Procedure
            | ObjectKind::Trigger
            | ObjectKind::Package
            | ObjectKind::PackageBody
            | ObjectKind::Type
            | ObjectKind::TypeBody => {
                let (kind, name) = match (object.kind, member_of) {
                    (_, Some(package)) => ("PACKAGE", package),
                    (ObjectKind::Function, _) => ("FUNCTION", object.name.as_str()),
                    (ObjectKind::Procedure, _) => ("PROCEDURE", object.name.as_str()),
                    (ObjectKind::Package, _) => ("PACKAGE", object.name.as_str()),
                    (ObjectKind::PackageBody, _) => ("PACKAGE BODY", object.name.as_str()),
                    (ObjectKind::Type, _) => ("TYPE", object.name.as_str()),
                    (ObjectKind::TypeBody, _) => ("TYPE BODY", object.name.as_str()),
                    _ => ("TRIGGER", object.name.as_str()),
                };
                let rows = self
                    .query_rows(catalog::SOURCE_SQL, &text_params(&[schema, kind, name]), options)
                    .await?;
                let lines: Vec<String> = rows
                    .iter()
                    .filter_map(|row| catalog::text_at(row, 0))
                    .map(|line| line.trim_end().to_owned())
                    .collect();
                Ok((!lines.is_empty()).then(|| format!("CREATE OR REPLACE {}", lines.join("\n"))))
            }
            ObjectKind::View => {
                let rows = self
                    .query_rows(catalog::VIEW_TEXT_SQL, &text_params(&[schema, &object.name]), options)
                    .await?;
                Ok(rows.first().and_then(|row| catalog::text_at(row, 0)).map(|text| {
                    format!(
                        "CREATE OR REPLACE VIEW {}.{} AS {}",
                        quote(schema),
                        quote(&object.name),
                        text.trim()
                    )
                }))
            }
            ObjectKind::Sequence => {
                let rows = self
                    .query_rows(catalog::SEQUENCE_SQL, &text_params(&[schema, &object.name]), options)
                    .await?;
                Ok(rows.first().map(|row| catalog::sequence_ddl(schema, &object.name, row)))
            }
            ObjectKind::Synonym => {
                let rows = self
                    .query_rows(catalog::SYNONYM_SQL, &text_params(&[schema, &object.name]), options)
                    .await?;
                Ok(rows
                    .first()
                    .and_then(|row| catalog::synonym_ddl(schema, &object.name, row)))
            }
            ObjectKind::DbLink => {
                let rows = self
                    .query_rows(catalog::DB_LINK_SQL, &text_params(&[schema, &object.name]), options)
                    .await?;
                Ok(rows.first().map(|row| catalog::db_link_ddl(schema, &object.name, row)))
            }
            _ => Ok(None),
        }
    }
}

pub(crate) fn text_params(values: &[&str]) -> Vec<Value> {
    values.iter().map(|value| Value::Text((*value).to_owned())).collect()
}

pub(crate) fn call_timeout(options: &CallOptions) -> Option<Duration> {
    match options.deadline() {
        Some(deadline) => Some(
            deadline
                .saturating_duration_since(tokio::time::Instant::now())
                .max(Duration::from_millis(1)),
        ),
        None => Some(DEFAULT_TIMEOUT),
    }
}

pub(crate) fn decode_rows(rows: Vec<Vec<serde_json::Value>>, type_names: &[String]) -> Vec<Vec<Value>> {
    rows.into_iter()
        .map(|row| {
            row.into_iter()
                .enumerate()
                .map(|(index, cell)| decode_cell(cell, type_names.get(index).map_or("", String::as_str)))
                .collect()
        })
        .collect()
}

pub(crate) fn result_columns(names: Vec<String>, type_names: &[String]) -> Arc<[ResultColumn]> {
    names
        .into_iter()
        .enumerate()
        .map(|(index, name)| result_column(name, type_names.get(index).map_or("", String::as_str)))
        .collect::<Vec<_>>()
        .into()
}

/// Send an envelope's notices and output lines to the sink, capped so
/// a chatty PL/SQL block cannot flood the results list.
pub(crate) async fn send_notices(
    sink: &mut dyn ResultSink,
    dbms_output: &[String],
    warnings: &[String],
) -> Result<(), DriverError> {
    const NOTICE_CAP: usize = 100;
    let total = dbms_output.len() + warnings.len();
    let mut sent = 0u64;
    for (severity, lines) in [("DBMS_OUTPUT", dbms_output), ("WARNING", warnings)] {
        for line in lines {
            if sent as usize >= NOTICE_CAP {
                break;
            }
            let flow = sink
                .accept(ResultEvent::Notice(ServerNotice {
                    severity: severity.to_owned(),
                    message: line.clone(),
                    code: None,
                }))
                .await;
            if flow == tablepro_core::SinkFlow::ConsumerGone {
                return Err(DriverError::Cancelled);
            }
            sent += 1;
        }
    }
    if total > NOTICE_CAP {
        let _ = sink.accept(ResultEvent::NoticeLimitReached { retained: sent }).await;
    }
    Ok(())
}

/// Stream a cursor into the sink, keeping at most `limit` rows where
/// one is set and reading one more to say whether there were more.
pub(crate) async fn stream_cursor(
    client: &mut OracleClient,
    sql: &str,
    params: &[serde_json::Value],
    limit: Option<u64>,
    sink: &mut dyn ResultSink,
    timeout: Option<Duration>,
    cancel: &CancellationToken,
) -> Result<u64, DriverError> {
    let opened = client
        .open_cursor(sql, (!params.is_empty()).then_some(params), timeout, cancel)
        .await?;
    if !opened.has_result_set {
        send_notices(sink, &opened.dbms_output, &opened.warnings).await?;
        let flow = sink
            .accept(ResultEvent::CommandCompleted {
                rows_affected: u64::try_from(opened.rows_affected).ok(),
            })
            .await;
        if flow == tablepro_core::SinkFlow::ConsumerGone {
            return Err(DriverError::Cancelled);
        }
        return Ok(0);
    }
    let type_names = opened.column_type_names.clone();
    let mut emitter = tablepro_core::ReadEmitter::new(sink);
    let outcome = stream_batches(client, opened, &type_names, limit, &mut emitter, cancel).await;
    match outcome {
        Ok((rows, truncated, notices)) => {
            if truncated {
                emitter
                    .send(ResultEvent::RowLimitReached {
                        retained: limit.unwrap_or(rows),
                    })
                    .await?;
            }
            emitter.finish_with(truncated).await?;
            for (severity, lines) in [("DBMS_OUTPUT", &notices.0), ("WARNING", &notices.1)] {
                for line in lines.iter().take(100) {
                    emitter
                        .send(ResultEvent::Notice(ServerNotice {
                            severity: severity.to_owned(),
                            message: line.clone(),
                            code: None,
                        }))
                        .await?;
                }
            }
            Ok(rows)
        }
        Err(error) => {
            client.close_cursor().await;
            Err(error)
        }
    }
}

async fn stream_batches(
    client: &mut OracleClient,
    opened: crate::protocol::CursorOpened,
    type_names: &[String],
    limit: Option<u64>,
    emitter: &mut tablepro_core::ReadEmitter<'_>,
    cancel: &CancellationToken,
) -> Result<(u64, bool, (Vec<String>, Vec<String>)), DriverError> {
    let notices = (opened.dbms_output.clone(), opened.warnings.clone());
    emitter
        .start(result_columns(opened.columns.clone(), type_names))
        .await?;
    let mut kept = 0u64;
    let mut batch_rows = opened.rows;
    let mut done = opened.done;
    loop {
        for row in decode_rows(batch_rows, type_names) {
            if limit.is_some_and(|limit| kept >= limit) {
                client.close_cursor().await;
                return Ok((kept, true, notices));
            }
            emitter.row(row).await?;
            kept += 1;
        }
        if done {
            return Ok((kept, false, notices));
        }
        let batch = client.fetch(cancel).await?;
        batch_rows = batch.rows;
        done = batch.done;
        if batch_rows.is_empty() && !done {
            // A client that answers empty batches forever would spin
            // here; treat it as the end of the cursor.
            return Ok((kept, false, notices));
        }
    }
}

async fn run_write_batch(
    client: &mut OracleClient,
    batch: &WriteBatch,
    options: &CallOptions,
) -> Result<WriteReport, DriverError> {
    match batch.kind {
        WriteKind::RowChanges => write_transaction(client, batch, options).await,
        // DDL and database changes commit implicitly in Oracle, so
        // each statement stands on its own.
        WriteKind::SchemaChanges | WriteKind::DatabaseChanges => write_sequential(client, batch, options).await,
    }
}

async fn write_transaction(
    client: &mut OracleClient,
    batch: &WriteBatch,
    options: &CallOptions,
) -> Result<WriteReport, DriverError> {
    execute_plain(client, "SAVEPOINT TABLEPRO_WRITE", options).await?;
    let mut report = Vec::with_capacity(batch.steps.len());
    for (index, step) in batch.steps.iter().enumerate() {
        match run_step(client, step, index, options).await {
            Ok(affected) => report.push(affected),
            Err(error) => {
                rollback(client).await;
                return Err(match error {
                    DriverError::RowGuardFailed { .. } => error,
                    other => DriverError::RolledBack {
                        statement_index: index,
                        source: Box::new(other),
                    },
                });
            }
        }
    }
    match execute_plain(client, "COMMIT", options).await {
        Ok(_) => Ok(WriteReport::new(report)),
        Err(error) => Err(match error {
            DriverError::ConnectionLost { .. } | DriverError::Cancelled | DriverError::Timeout { .. } => {
                DriverError::CommitOutcomeUnknown {
                    token: None,
                    source: Box::new(error),
                }
            }
            other => {
                rollback(client).await;
                DriverError::RolledBack {
                    statement_index: batch.steps.len(),
                    source: Box::new(other),
                }
            }
        }),
    }
}

async fn write_sequential(
    client: &mut OracleClient,
    batch: &WriteBatch,
    options: &CallOptions,
) -> Result<WriteReport, DriverError> {
    let mut report = Vec::with_capacity(batch.steps.len());
    for (index, step) in batch.steps.iter().enumerate() {
        match run_step(client, step, index, options).await {
            Ok(affected) => report.push(affected),
            Err(error) => {
                return Err(if index == 0 {
                    match error {
                        DriverError::RowGuardFailed { .. } => error,
                        other => DriverError::RolledBack {
                            statement_index: 0,
                            source: Box::new(other),
                        },
                    }
                } else {
                    DriverError::PartiallyApplied {
                        applied: index,
                        statement_index: index,
                        failed_outcome: StatementOutcome::Failed,
                        source: Box::new(error),
                    }
                });
            }
        }
    }
    Ok(WriteReport::new(report))
}

/// One guarded step: the probe first where the guard asks for one,
/// then the statement, then the affected count where it proves the row.
async fn run_step(
    client: &mut OracleClient,
    step: &tablepro_core::statement::GuardedStatement,
    index: usize,
    options: &CallOptions,
) -> Result<Option<u64>, DriverError> {
    if let Some((probe, rows)) = step.guard.probe() {
        let counted = count_statement(client, probe, options).await?;
        if counted != rows {
            return Err(DriverError::RowGuardFailed {
                statement_index: index,
                expected: rows,
                actual: counted,
            });
        }
    }
    let envelope = execute_statement(client, &step.statement, options).await?;
    let affected = u64::try_from(envelope.rows_affected).ok();
    if let Some(expected) = match step.guard {
        tablepro_core::statement::RowGuard::AffectedExactly(expected) => Some(expected),
        _ => None,
    } {
        match affected {
            Some(actual) if actual == expected => {}
            Some(actual) => {
                return Err(DriverError::RowGuardFailed {
                    statement_index: index,
                    expected,
                    actual,
                });
            }
            None => return Err(DriverError::GuardUnsupported { statement_index: index }),
        }
    }
    Ok(affected)
}

async fn count_statement(
    client: &mut OracleClient,
    statement: &Statement,
    options: &CallOptions,
) -> Result<u64, DriverError> {
    let envelope = execute_statement(client, statement, options).await?;
    let rows = decode_rows(envelope.rows, &envelope.column_type_names);
    rows.first()
        .and_then(|row| catalog::i64_at(row, 0))
        .and_then(|count| u64::try_from(count).ok())
        .ok_or_else(|| DriverError::Protocol("Oracle probe returned no integer".to_owned()))
}

async fn execute_statement(
    client: &mut OracleClient,
    statement: &Statement,
    options: &CallOptions,
) -> Result<Envelope, DriverError> {
    let params: Vec<serde_json::Value> = statement.params().iter().map(encode_parameter).collect();
    client
        .execute(
            statement.sql(),
            (!params.is_empty()).then_some(params.as_slice()),
            1,
            call_timeout(options),
            options.cancel(),
        )
        .await
}

async fn execute_plain(client: &mut OracleClient, sql: &str, options: &CallOptions) -> Result<Envelope, DriverError> {
    client
        .execute(sql, None, 0, call_timeout(options), options.cancel())
        .await
}

async fn rollback(client: &mut OracleClient) {
    let cancel = CancellationToken::new();
    let _ = client
        .execute("ROLLBACK", None, 0, Some(DEFAULT_TIMEOUT), &cancel)
        .await;
}
