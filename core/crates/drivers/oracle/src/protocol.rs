//! The thin client in process: Oracle's own `oracledb` crate, still in
//! beta, on a worker thread of its own per session, since its API is
//! synchronous and a call blocks until the server answers. The async
//! side sends one command at a time and awaits its reply, which is
//! the shape the connection and editor code already speak: an
//! envelope of text or bytes cells, numbers and dates as ISO text so
//! a NUMBER keeps every digit.
//!
//! Cancellation is the beta's gap: it has no break call another
//! thread can make, so a cancelled call is bounded by its call
//! timeout, which the client recovers from by resetting the session,
//! and the session is given up as lost where no timeout bounds it.
//! The OCI and OCI8 drivers are not here at all; the spec refuses
//! them before a client is made, since they need Oracle Instant
//! Client on the machine.

use std::io::Read;
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine;
use tablepro_core::column::ColumnKind;
use tablepro_core::statement::BoundParam;
use tablepro_core::value::{JsonText, OtherValue, SqlDecimal, SqlInterval, Temporal, Value};
use tablepro_core::{DriverError, LossPhase, ReadOnlyRefusal, ServerCode, ServerDiagnostics, TimeoutPhase, TlsFailure};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::types::kind_for;

/// How long past its deadline a call waits for the worker to answer
/// before the session is given up as lost.
const CANCEL_GRACE: Duration = Duration::from_secs(5);
const CURSOR_BATCH_ROWS: usize = 1_000;
const CURSOR_BATCH_BYTES: usize = 4 << 20;
/// The widest LOB a cell carries, as the old helper capped it.
const LOB_CELL_LIMIT: usize = 64 << 20;
const DBMS_OUTPUT_MAX_LINES: usize = 10_000;

#[derive(Clone)]
pub(crate) struct ConnectConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub service_name: String,
    pub sid: String,
    pub role: String,
    pub schema: String,
    pub tls_mode: String,
    pub ca_certificate_path: String,
    pub connect_timeout_seconds: f64,
    /// A connect string the spec carries whole: a TNS alias the
    /// client resolves through tnsnames.ora, or a long descriptor.
    /// Empty where host, port and service or SID spell it instead.
    pub connect_string: String,
    /// The extended spec's session options. Read-only, the time zone
    /// and the startup script are applied on connect; keep-alive is
    /// the connection's own ping, and auto-disconnect and transaction
    /// control are carried for the spec's sake until a mechanism
    /// applies them.
    pub read_only: bool,
    pub time_zone: String,
    pub startup_script: String,
    pub keep_alive_seconds: u64,
    #[expect(dead_code, reason = "stored from the spec until a mechanism applies it")]
    pub auto_disconnect_seconds: u64,
    pub transaction_control: String,
}

impl ConnectConfig {
    /// The target as a person reads it, for a connect error: the
    /// effective host and port, whether a SID or a service name was
    /// asked for, and the driver. Never the password.
    pub(crate) fn describe(&self) -> String {
        let database = if !self.sid.is_empty() {
            format!("SID {}", self.sid)
        } else if !self.service_name.is_empty() {
            format!("service {}", self.service_name)
        } else {
            format!("connect string {}", self.connect_string)
        };
        format!("thin driver, host {} port {}, {database}", self.host, self.port)
    }
}

/// The descriptor the client dials. A SID travels as `(SID=...)` and
/// a service name as `(SERVICE_NAME=...)`, never one spelled as the
/// other: a listener that has the SID registered refuses the service
/// name with ORA-12514, and the other way round.
fn connect_string(config: &ConnectConfig) -> String {
    if !config.connect_string.is_empty() {
        return config.connect_string.clone();
    }
    let protocol = if config.tls_mode == "disabled" { "TCP" } else { "TCPS" };
    let connect_data = if !config.sid.is_empty() {
        format!("(SID={})", descriptor_value(&config.sid))
    } else {
        format!("(SERVICE_NAME={})", descriptor_value(&config.service_name))
    };
    format!(
        "(DESCRIPTION=(ADDRESS=(PROTOCOL={protocol})(HOST={})(PORT={}))(CONNECT_DATA={connect_data}))",
        descriptor_value(&config.host),
        config.port
    )
}

/// A descriptor value, quoted where it carries a character the
/// descriptor grammar would read as its own.
fn descriptor_value(value: &str) -> String {
    if value
        .chars()
        .any(|character| matches!(character, '(' | ')' | '=' | '"' | ' ' | '\t'))
    {
        format!("\"{}\"", value.replace('"', ""))
    } else {
        value.to_owned()
    }
}

#[derive(Debug, Default)]
pub(crate) struct Envelope {
    pub columns: Vec<String>,
    pub column_type_names: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    pub rows_affected: i64,
    pub has_result_set: bool,
    pub is_truncated: bool,
    pub session_lost: bool,
    pub dbms_output: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default)]
pub(crate) struct CursorOpened {
    pub columns: Vec<String>,
    pub column_type_names: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    pub rows_affected: i64,
    pub has_result_set: bool,
    pub done: bool,
    pub session_lost: bool,
    pub dbms_output: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default)]
pub(crate) struct CursorBatch {
    pub rows: Vec<Vec<serde_json::Value>>,
    pub done: bool,
    pub session_lost: bool,
}

/// One bound value. The dialect wraps the marker in a conversion
/// where the text needs one, so a bind is text, bytes or null, as it
/// was to the old helper.
enum BindValue {
    Text(String),
    Bytes(Vec<u8>),
    Null,
}

fn bind_values(parameters: Option<&[serde_json::Value]>) -> Vec<BindValue> {
    parameters
        .unwrap_or_default()
        .iter()
        .map(|cell| match cell {
            serde_json::Value::String(text) => BindValue::Text(text.clone()),
            serde_json::Value::Object(object) => object
                .get("bytes")
                .and_then(serde_json::Value::as_str)
                .and_then(|bytes| base64::engine::general_purpose::STANDARD.decode(bytes).ok())
                .map_or(BindValue::Null, BindValue::Bytes),
            _ => BindValue::Null,
        })
        .collect()
}

static NULL_BIND: Option<String> = None;

fn bind_refs(values: &[BindValue]) -> Vec<&dyn oracledb::ToDbValue> {
    values
        .iter()
        .map(|value| -> &dyn oracledb::ToDbValue {
            match value {
                BindValue::Text(text) => text,
                BindValue::Bytes(bytes) => bytes,
                BindValue::Null => &NULL_BIND,
            }
        })
        .collect()
}

enum Command {
    Execute {
        sql: String,
        parameters: Vec<BindValue>,
        row_cap: u64,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<Envelope, DriverError>>,
    },
    Explain {
        sql: String,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<Envelope, DriverError>>,
    },
    OpenCursor {
        sql: String,
        parameters: Vec<BindValue>,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<CursorOpened, DriverError>>,
    },
    Fetch {
        reply: oneshot::Sender<Result<CursorBatch, DriverError>>,
    },
    CloseCursor {
        reply: oneshot::Sender<()>,
    },
    Ping {
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<(), DriverError>>,
    },
    Close,
}

struct SessionInfo {
    server_version: String,
    current_schema: String,
}

pub(crate) struct OracleClient {
    commands: Option<mpsc::Sender<Command>>,
    pub server_version: String,
    pub current_schema: String,
    dead: bool,
}

impl OracleClient {
    pub async fn connect(config: ConnectConfig) -> Result<Self, DriverError> {
        let (commands, receiver) = mpsc::channel::<Command>();
        let (info_reply, info) = oneshot::channel();
        std::thread::Builder::new()
            .name("tablepro-oracle".to_owned())
            .spawn(move || worker(config, receiver, info_reply))
            .map_err(|error| DriverError::Protocol(format!("Oracle client thread: {error}")))?;
        // Where the caller gives up first, the command sender drops
        // with this future and the worker leaves after connecting.
        let info = info.await.map_err(|_| DriverError::ConnectionLost {
            during: LossPhase::Idle,
        })??;
        Ok(Self {
            commands: Some(commands),
            server_version: info.server_version,
            current_schema: info.current_schema,
            dead: false,
        })
    }

    pub fn is_dead(&self) -> bool {
        self.dead
    }

    fn ensure_alive(&self) -> Result<(), DriverError> {
        if self.dead {
            return Err(DriverError::ConnectionLost {
                during: LossPhase::Idle,
            });
        }
        Ok(())
    }

    /// Send one command and await its reply. A cancel or the deadline
    /// cannot stop the worker mid-call, so either gives the session
    /// up: the reply, when it comes, goes nowhere, and no later call
    /// queues behind a statement nobody is waiting for.
    async fn call<T>(
        &mut self,
        make: impl FnOnce(oneshot::Sender<Result<T, DriverError>>) -> Command,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<T, DriverError> {
        self.ensure_alive()?;
        let (reply, answer) = oneshot::channel();
        let sent = self
            .commands
            .as_ref()
            .is_some_and(|commands| commands.send(make(reply)).is_ok());
        if !sent {
            self.dead = true;
            return Err(DriverError::ConnectionLost {
                during: LossPhase::Idle,
            });
        }
        let deadline = timeout.map(|timeout| tokio::time::Instant::now() + timeout + CANCEL_GRACE);
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => {
                self.dead = true;
                return Err(DriverError::Cancelled);
            }
            () = sleep_until(deadline) => {
                self.dead = true;
                return Err(DriverError::Timeout {
                    phase: TimeoutPhase::Statement,
                    server_cancelled: false,
                });
            }
            answer = answer => answer,
        };
        let result = result.unwrap_or_else(|_| {
            Err(DriverError::ConnectionLost {
                during: LossPhase::Statement,
            })
        });
        if matches!(result, Err(DriverError::ConnectionLost { .. })) {
            self.dead = true;
        }
        result
    }

    pub async fn execute(
        &mut self,
        sql: &str,
        parameters: Option<&[serde_json::Value]>,
        row_cap: u64,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<Envelope, DriverError> {
        let sql = sql.to_owned();
        let parameters = bind_values(parameters);
        let envelope = self
            .call(
                |reply| Command::Execute {
                    sql,
                    parameters,
                    row_cap,
                    timeout,
                    reply,
                },
                timeout,
                cancel,
            )
            .await?;
        if envelope.session_lost {
            self.dead = true;
        }
        Ok(envelope)
    }

    pub async fn explain(
        &mut self,
        sql: &str,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<Envelope, DriverError> {
        let sql = sql.to_owned();
        self.call(|reply| Command::Explain { sql, timeout, reply }, timeout, cancel)
            .await
    }

    pub async fn open_cursor(
        &mut self,
        sql: &str,
        parameters: Option<&[serde_json::Value]>,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<CursorOpened, DriverError> {
        let sql = sql.to_owned();
        let parameters = bind_values(parameters);
        let opened = self
            .call(
                |reply| Command::OpenCursor {
                    sql,
                    parameters,
                    timeout,
                    reply,
                },
                timeout,
                cancel,
            )
            .await?;
        if opened.session_lost {
            self.dead = true;
        }
        Ok(opened)
    }

    pub async fn fetch(&mut self, cancel: &CancellationToken) -> Result<CursorBatch, DriverError> {
        // Fetching is moving rows the query already produced, so it
        // takes no statement deadline, as the old helper's cursor did.
        let batch = self.call(|reply| Command::Fetch { reply }, None, cancel).await?;
        if batch.session_lost {
            self.dead = true;
        }
        Ok(batch)
    }

    pub async fn close_cursor(&mut self) {
        if self.dead {
            return;
        }
        let (reply, answer) = oneshot::channel();
        let sent = self
            .commands
            .as_ref()
            .is_some_and(|commands| commands.send(Command::CloseCursor { reply }).is_ok());
        if sent {
            let _ = tokio::time::timeout(CANCEL_GRACE, answer).await;
        }
    }

    pub async fn ping(&mut self, timeout: Option<Duration>, cancel: &CancellationToken) -> Result<(), DriverError> {
        self.call(|reply| Command::Ping { timeout, reply }, timeout, cancel)
            .await
    }

    pub async fn close(&mut self) {
        self.dead = true;
        if let Some(commands) = self.commands.take() {
            let _ = commands.send(Command::Close);
        }
    }
}

async fn sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// The worker thread: connect, set the session up, then serve
/// commands until close or the client goes away.
fn worker(
    config: ConnectConfig,
    commands: mpsc::Receiver<Command>,
    info_reply: oneshot::Sender<Result<SessionInfo, DriverError>>,
) {
    let session = match Session::connect(&config) {
        Ok(session) => session,
        Err(error) => {
            let _ = info_reply.send(Err(error));
            return;
        }
    };
    let (mut session, info) = session;
    if info_reply.send(Ok(info)).is_err() {
        return;
    }
    while let Ok(command) = commands.recv() {
        match command {
            Command::Execute {
                sql,
                parameters,
                row_cap,
                timeout,
                reply,
            } => {
                let _ = reply.send(session.execute(&sql, &parameters, row_cap, timeout));
            }
            Command::Explain { sql, timeout, reply } => {
                let _ = reply.send(session.explain(&sql, timeout));
            }
            Command::OpenCursor {
                sql,
                parameters,
                timeout,
                reply,
            } => {
                let _ = reply.send(session.open_cursor(&sql, &parameters, timeout));
            }
            Command::Fetch { reply } => {
                let _ = reply.send(session.fetch());
            }
            Command::CloseCursor { reply } => {
                session.cursor = None;
                let _ = reply.send(());
            }
            Command::Ping { timeout, reply } => {
                let _ = reply.send(session.ping(timeout));
            }
            Command::Close => return,
        }
    }
}

struct OpenCursor {
    cursor: oracledb::Cursor,
    type_names: Vec<String>,
    /// The row that proved there are more, held for the next batch.
    pending: Option<Vec<serde_json::Value>>,
    done: bool,
}

struct Session {
    connection: oracledb::Connection,
    cursor: Option<OpenCursor>,
    /// DBMS_OUTPUT is enabled once per physical session, lazily,
    /// because enabling it is itself a statement on the session.
    dbms_output_enabled: bool,
    dead: bool,
}

impl Session {
    fn connect(config: &ConnectConfig) -> Result<(Self, SessionInfo), DriverError> {
        let mut oracle_config = oracledb::Config::default()
            .set_credentials(&config.username, &config.password)
            .set_auth_mode(match config.role.as_str() {
                "sysdba" => oracledb::AUTH_MODE_SYSDBA,
                "sysoper" => oracledb::AUTH_MODE_SYSOPER,
                _ => oracledb::AUTH_MODE_DEFAULT,
            })
            .set_program("TablePro")
            .map_err(map_error)?;
        if config.connect_timeout_seconds > 0.0 {
            oracle_config = oracle_config
                .set_transport_connect_timeout(Some(Duration::from_secs_f64(config.connect_timeout_seconds)));
        }
        // A CA path that is a wallet directory, holding ewallet.pem,
        // is the one certificate store the client reads; the connect
        // form's CA file and client identity are refused before here.
        let ca_path = std::path::Path::new(&config.ca_certificate_path);
        if !config.ca_certificate_path.is_empty() && ca_path.join("ewallet.pem").is_file() {
            oracle_config = oracle_config.set_wallet_location(&config.ca_certificate_path);
        }
        let oracle_config = oracle_config
            .set_connect_string(&connect_string(config))
            .map_err(map_error)?;
        let connection = oracledb::connect(oracle_config).map_err(map_connect_error)?;
        let mut session = Self {
            connection,
            cursor: None,
            dbms_output_enabled: false,
            dead: false,
        };
        if config.connect_timeout_seconds > 0.0 {
            let _ = session
                .connection
                .set_call_timeout(Some(Duration::from_secs_f64(config.connect_timeout_seconds)));
        }
        let setup = session.set_up(config);
        let _ = session.connection.set_call_timeout(None);
        let info = setup?;
        Ok((session, info))
    }

    /// The session settings a connection carries, in the order they
    /// have to land: the schema names resolve against, the time zone,
    /// the startup script, and read-only last, since its transaction
    /// is the one the first statement then runs in.
    fn set_up(&mut self, config: &ConnectConfig) -> Result<SessionInfo, DriverError> {
        if !config.schema.trim().is_empty() {
            let sql = format!(
                "ALTER SESSION SET CURRENT_SCHEMA = {}",
                quote_identifier(config.schema.trim())
            );
            self.connection.execute(&sql, &[]).map_err(map_error)?;
        }
        if !config.time_zone.trim().is_empty() {
            let time_zone = config.time_zone.trim();
            if !valid_time_zone(time_zone) {
                return Err(DriverError::Protocol(format!(
                    "Oracle connection spec: time zone {time_zone:?} is not a region name or an offset such as +07:00"
                )));
            }
            let sql = format!("ALTER SESSION SET TIME_ZONE = '{}'", time_zone.replace('\'', "''"));
            self.connection.execute(&sql, &[]).map_err(map_error)?;
        }
        for statement in startup_statements(&config.startup_script) {
            self.connection.execute(statement, &[]).map_err(map_error)?;
        }
        if config.read_only {
            // A read-only transaction ends at the first commit or DDL,
            // so this is the server's half of read-only; the client
            // guard the connection turns on is the half that holds
            // for the session's whole life.
            self.connection
                .execute("SET TRANSACTION READ ONLY", &[])
                .map_err(map_error)?;
        }
        // SYS_CONTEXT works for every role, including SYSDBA on a
        // closed database where V$ views may not answer. There is no
        // DB_VERSION USERENV parameter (ORA-02003); the banner comes
        // from V$VERSION and stays optional for the same reason.
        let row = self
            .connection
            .query_row(
                "SELECT SYS_CONTEXT('USERENV','CURRENT_SCHEMA'), SYS_CONTEXT('USERENV','SID') FROM DUAL",
                &[],
            )
            .map_err(map_error)?;
        let text = |index: usize| row.get::<Option<String>>(index).ok().flatten().unwrap_or_default();
        let server_version = self
            .connection
            .query_row("SELECT BANNER FROM V$VERSION WHERE ROWNUM = 1", &[])
            .ok()
            .and_then(|row| row.get::<Option<String>>(0).ok().flatten())
            .unwrap_or_default();
        Ok(SessionInfo {
            current_schema: text(0),
            server_version,
        })
    }

    fn ensure_alive(&self) -> Result<(), DriverError> {
        if self.dead {
            return Err(DriverError::ConnectionLost {
                during: LossPhase::Idle,
            });
        }
        Ok(())
    }

    /// Run one call under its deadline. The call timeout is a socket
    /// timeout the client recovers from by resetting the session, so
    /// a statement that runs past it stops on the server too.
    fn timed<T>(
        &mut self,
        timeout: Option<Duration>,
        call: impl FnOnce(&mut Self) -> Result<T, DriverError>,
    ) -> Result<T, DriverError> {
        self.ensure_alive()?;
        let _ = self.connection.set_call_timeout(timeout);
        let result = call(self);
        let _ = self.connection.set_call_timeout(None);
        if matches!(result, Err(DriverError::ConnectionLost { .. })) {
            self.dead = true;
        }
        result
    }

    fn execute(
        &mut self,
        sql: &str,
        parameters: &[BindValue],
        row_cap: u64,
        timeout: Option<Duration>,
    ) -> Result<Envelope, DriverError> {
        self.timed(timeout, |session| {
            let mut warnings = Vec::new();
            if let Some(warning) = session.enable_dbms_output() {
                warnings.push(warning);
            }
            let result = session.run(sql, parameters, row_cap);
            let (lines, warning) = session.drain_dbms_output();
            if let Some(warning) = warning {
                warnings.push(warning);
            }
            match result {
                Ok(mut envelope) => {
                    envelope.dbms_output = lines;
                    envelope.warnings.extend(warnings);
                    envelope.session_lost = session.dead;
                    Ok(envelope)
                }
                // Output produced before the error rides on its text,
                // since an error has no envelope to carry it.
                Err(error) if !lines.is_empty() => Err(append_output(error, &lines)),
                Err(error) => Err(error),
            }
        })
    }

    fn run(&mut self, sql: &str, parameters: &[BindValue], row_cap: u64) -> Result<Envelope, DriverError> {
        let binds = bind_refs(parameters);
        if routes_to_exec(sql) {
            let result = self.connection.execute(sql, &binds).map_err(map_error)?;
            return Ok(Envelope {
                rows_affected: i64::try_from(result.rows_affected()).unwrap_or(i64::MAX),
                ..Envelope::default()
            });
        }
        let mut cursor = self.connection.query(sql, &binds).map_err(map_error)?;
        let (columns, type_names) = describe(cursor.columns());
        let mut envelope = Envelope {
            columns,
            column_type_names: type_names.clone(),
            has_result_set: true,
            ..Envelope::default()
        };
        for row in &mut cursor {
            if row_cap > 0 && envelope.rows.len() as u64 >= row_cap {
                envelope.is_truncated = true;
                break;
            }
            let mut row = row.map_err(map_error)?;
            envelope
                .rows
                .push(row_cells(&mut row, &type_names, &mut envelope.warnings));
        }
        Ok(envelope)
    }

    fn open_cursor(
        &mut self,
        sql: &str,
        parameters: &[BindValue],
        timeout: Option<Duration>,
    ) -> Result<CursorOpened, DriverError> {
        self.cursor = None;
        if routes_to_exec(sql) {
            let envelope = self.execute(sql, parameters, 0, timeout)?;
            return Ok(CursorOpened {
                rows_affected: envelope.rows_affected,
                done: true,
                session_lost: envelope.session_lost,
                dbms_output: envelope.dbms_output,
                warnings: envelope.warnings,
                ..CursorOpened::default()
            });
        }
        self.timed(timeout, |session| {
            let mut warnings = Vec::new();
            if let Some(warning) = session.enable_dbms_output() {
                warnings.push(warning);
            }
            let binds = bind_refs(parameters);
            let cursor = session.connection.query(sql, &binds).map_err(map_error)?;
            let (columns, type_names) = describe(cursor.columns());
            session.cursor = Some(OpenCursor {
                cursor,
                type_names: type_names.clone(),
                pending: None,
                done: false,
            });
            let (rows, done) = session.next_batch(&mut warnings)?;
            let (lines, warning) = session.drain_dbms_output();
            if let Some(warning) = warning {
                warnings.push(warning);
            }
            Ok(CursorOpened {
                columns,
                column_type_names: type_names,
                rows,
                has_result_set: true,
                done,
                session_lost: session.dead,
                dbms_output: lines,
                warnings,
                ..CursorOpened::default()
            })
        })
    }

    fn fetch(&mut self) -> Result<CursorBatch, DriverError> {
        self.ensure_alive()?;
        let mut warnings = Vec::new();
        let (rows, done) = self.next_batch(&mut warnings)?;
        Ok(CursorBatch {
            rows,
            done,
            session_lost: self.dead,
        })
    }

    fn next_batch(&mut self, warnings: &mut Vec<String>) -> Result<(Vec<Vec<serde_json::Value>>, bool), DriverError> {
        let Some(open) = self.cursor.as_mut() else {
            return Err(DriverError::Protocol(
                "no Oracle cursor is open for this fetch".to_owned(),
            ));
        };
        if open.done {
            return Ok((Vec::new(), true));
        }
        let type_names = open.type_names.clone();
        let mut rows = Vec::new();
        let mut bytes = 0usize;
        if let Some(pending) = open.pending.take() {
            bytes += cells_bytes(&pending);
            rows.push(pending);
        }
        loop {
            if rows.len() >= CURSOR_BATCH_ROWS || bytes >= CURSOR_BATCH_BYTES {
                return Ok((rows, false));
            }
            match open.cursor.next() {
                Some(Ok(mut row)) => {
                    let cells = row_cells(&mut row, &type_names, warnings);
                    bytes += cells_bytes(&cells);
                    rows.push(cells);
                }
                Some(Err(error)) => {
                    let error = map_error(error);
                    if matches!(error, DriverError::ConnectionLost { .. }) {
                        self.dead = true;
                    }
                    return Err(error);
                }
                None => {
                    open.done = true;
                    return Ok((rows, true));
                }
            }
        }
    }

    fn explain(&mut self, sql: &str, timeout: Option<Duration>) -> Result<Envelope, DriverError> {
        self.timed(timeout, |session| {
            // DBMS_XPLAN.DISPLAY renders the plan Oracle itself would
            // show in SQL*Plus, predicates and notes included.
            let statement_id = plan_statement_id();
            let explain = format!(
                "EXPLAIN PLAN SET STATEMENT_ID = '{}' FOR {}",
                statement_id,
                trim_terminator(sql)
            );
            session.connection.execute(&explain, &[]).map_err(map_error)?;
            let query = format!(
                "SELECT PLAN_TABLE_OUTPUT FROM TABLE(DBMS_XPLAN.DISPLAY('PLAN_TABLE', '{statement_id}', 'ALL'))"
            );
            let lines = session.plan_lines(&query);
            let cleanup = format!("DELETE FROM PLAN_TABLE WHERE STATEMENT_ID = '{statement_id}'");
            let _ = session.connection.execute(&cleanup, &[]);
            let lines = lines?;
            Ok(Envelope {
                columns: vec!["QUERY PLAN".to_owned()],
                column_type_names: vec!["VARCHAR2".to_owned()],
                rows: lines.into_iter().map(|line| vec![text(&line)]).collect(),
                has_result_set: true,
                session_lost: session.dead,
                ..Envelope::default()
            })
        })
    }

    fn plan_lines(&mut self, query: &str) -> Result<Vec<String>, DriverError> {
        let mut cursor = self.connection.query(query, &[]).map_err(map_error)?;
        let mut lines = Vec::new();
        for row in &mut cursor {
            let row = row.map_err(map_error)?;
            lines.push(row.get::<Option<String>>(0).ok().flatten().unwrap_or_default());
        }
        Ok(lines)
    }

    fn ping(&mut self, timeout: Option<Duration>) -> Result<(), DriverError> {
        self.timed(timeout, |session| session.connection.ping().map_err(map_error))
    }

    fn enable_dbms_output(&mut self) -> Option<String> {
        if self.dbms_output_enabled {
            return None;
        }
        match self.connection.execute("BEGIN DBMS_OUTPUT.ENABLE(NULL); END;", &[]) {
            Ok(_) => {
                self.dbms_output_enabled = true;
                None
            }
            Err(error) => {
                let error = map_error(error);
                if matches!(error, DriverError::ConnectionLost { .. }) {
                    self.dead = true;
                }
                Some(format!("DBMS_OUTPUT could not be enabled: {error}"))
            }
        }
    }

    fn drain_dbms_output(&mut self) -> (Vec<String>, Option<String>) {
        if !self.dbms_output_enabled {
            return (Vec::new(), None);
        }
        let mut lines = Vec::new();
        while lines.len() < DBMS_OUTPUT_MAX_LINES {
            // The line bind is sized by the hint's length, as the
            // client's own guide spells the call.
            let hint = " ".repeat(32767);
            let result = self
                .connection
                .execute("BEGIN DBMS_OUTPUT.GET_LINE(:1, :2); END;", &[&hint, &0]);
            let mut result = match result {
                Ok(result) => result,
                Err(error) => {
                    let error = map_error(error);
                    if matches!(error, DriverError::ConnectionLost { .. }) {
                        self.dead = true;
                    }
                    return (lines, Some(format!("DBMS_OUTPUT could not be read: {error}")));
                }
            };
            let out = result.out_bind_data();
            let status = out.get::<i32>(1).unwrap_or(1);
            if status != 0 {
                return (lines, None);
            }
            lines.push(out.get::<Option<String>>(0).ok().flatten().unwrap_or_default());
        }
        (
            lines,
            Some(format!("DBMS_OUTPUT was truncated at {DBMS_OUTPUT_MAX_LINES} lines")),
        )
    }
}

fn append_output(error: DriverError, lines: &[String]) -> DriverError {
    let output = format!("\nDBMS_OUTPUT:\n{}", lines.join("\n"));
    match error {
        DriverError::Server(mut diagnostics) => {
            diagnostics.message.push_str(&output);
            DriverError::Server(diagnostics)
        }
        DriverError::Protocol(message) => DriverError::Protocol(format!("{message}{output}")),
        other => other,
    }
}

fn describe(columns: &[oracledb::Metadata]) -> (Vec<String>, Vec<String>) {
    (
        columns.iter().map(|column| column.name().to_owned()).collect(),
        columns.iter().map(|column| column.data_type()).collect(),
    )
}

fn cells_bytes(cells: &[serde_json::Value]) -> usize {
    cells
        .iter()
        .map(|cell| match cell {
            serde_json::Value::String(text) => text.len(),
            serde_json::Value::Object(object) => object
                .get("bytes")
                .and_then(serde_json::Value::as_str)
                .map_or(0, str::len),
            _ => 0,
        })
        .sum()
}

/// One row as cells, read under each column's Oracle type. A value
/// the client cannot hand over as its type stays a warning and a
/// null rather than failing the whole result.
fn row_cells(row: &mut oracledb::Row, type_names: &[String], warnings: &mut Vec<String>) -> Vec<serde_json::Value> {
    let columns: Vec<(String, &'static oracledb::DbType)> = row
        .columns()
        .iter()
        .map(|column| (column.name().to_owned(), column.db_type()))
        .collect();
    columns
        .iter()
        .enumerate()
        .map(|(index, (name, db_type))| {
            cell(row, index, db_type, type_names.get(index).map_or("", String::as_str)).unwrap_or_else(|error| {
                warnings.push(format!("column {name} could not be read: {error}"));
                serde_json::Value::Null
            })
        })
        .collect()
}

fn cell(
    row: &mut oracledb::Row,
    index: usize,
    db_type: &'static oracledb::DbType,
    type_name: &str,
) -> Result<serde_json::Value, oracledb::Error> {
    use oracledb as db;
    let text_cell = |value: Option<String>| value.map_or(serde_json::Value::Null, |value| text(&value));
    if db_type == db::DB_TYPE_CLOB || db_type == db::DB_TYPE_NCLOB {
        return match row.take::<Option<db::Lob>>(index)? {
            Some(mut lob) => Ok(text(&read_lob_text(&mut lob)?)),
            None => Ok(serde_json::Value::Null),
        };
    }
    if db_type == db::DB_TYPE_BLOB || db_type == db::DB_TYPE_BFILE {
        return match row.take::<Option<db::Lob>>(index)? {
            Some(mut lob) => Ok(bytes_cell(&read_lob_bytes(&mut lob)?)),
            None => Ok(serde_json::Value::Null),
        };
    }
    if db_type == db::DB_TYPE_BINARY_FLOAT {
        return Ok(row
            .get::<Option<f32>>(index)?
            .map_or(serde_json::Value::Null, |value| text(&float_text(f64::from(value)))));
    }
    if db_type == db::DB_TYPE_BINARY_DOUBLE {
        return Ok(row
            .get::<Option<f64>>(index)?
            .map_or(serde_json::Value::Null, |value| text(&float_text(value))));
    }
    if db_type == db::DB_TYPE_BOOLEAN {
        return Ok(row
            .get::<Option<bool>>(index)?
            .map_or(serde_json::Value::Null, |value| {
                text(if value { "TRUE" } else { "FALSE" })
            }));
    }
    if db_type == db::DB_TYPE_DATE
        || db_type == db::DB_TYPE_TIMESTAMP
        || db_type == db::DB_TYPE_TIMESTAMP_TZ
        || db_type == db::DB_TYPE_TIMESTAMP_LTZ
    {
        return Ok(row
            .get::<Option<db::OracleTimestamp>>(index)?
            .map_or(serde_json::Value::Null, |stamp| {
                if db_type == db::DB_TYPE_DATE {
                    text(&format!("{:04}-{:02}-{:02}", stamp.year(), stamp.month(), stamp.day()))
                } else {
                    // A zoned timestamp arrives as the UTC instant, its
                    // own zone already folded in by the client.
                    text(&stamp.to_string())
                }
            }));
    }
    if db_type == db::DB_TYPE_INTERVAL_YM {
        return Ok(row
            .get::<Option<db::OracleIntervalYM>>(index)?
            .map_or(serde_json::Value::Null, |interval| text(&interval_ym_text(interval))));
    }
    if db_type == db::DB_TYPE_INTERVAL_DS {
        return Ok(row
            .get::<Option<db::OracleIntervalDS>>(index)?
            .map_or(serde_json::Value::Null, |interval| text(&interval_ds_text(interval))));
    }
    if db_type == db::DB_TYPE_RAW || db_type == db::DB_TYPE_LONG_RAW {
        return Ok(row
            .get::<Option<Vec<u8>>>(index)?
            .map_or(serde_json::Value::Null, |bytes| bytes_cell(&bytes)));
    }
    if db_type == db::DB_TYPE_JSON {
        return Ok(row
            .get::<Option<db::JsonValue>>(index)?
            .map_or(serde_json::Value::Null, |value| text(&json_text(&value))));
    }
    // Text, NUMBER as its exact decimal text, ROWID, and whatever
    // else the client hands over as a string.
    let _ = type_name;
    Ok(text_cell(row.get::<Option<String>>(index)?))
}

fn read_lob_bytes(lob: &mut oracledb::Lob) -> Result<Vec<u8>, oracledb::Error> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    while bytes.len() < LOB_CELL_LIMIT {
        let wanted = chunk.len().min(LOB_CELL_LIMIT - bytes.len());
        let read = lob.read(&mut chunk[..wanted]).map_err(|error| lob_error(&error))?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    Ok(bytes)
}

fn read_lob_text(lob: &mut oracledb::Lob) -> Result<String, oracledb::Error> {
    let bytes = read_lob_bytes(lob)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn lob_error(error: &std::io::Error) -> oracledb::Error {
    // The client reports LOB reads as io errors; there is no public
    // constructor for its own error, so the read is retried through
    // a conversion the row code turns into a warning either way.
    let _ = error;
    oracledb::Error::from(std::io::Error::new(error.kind(), error.to_string()))
}

fn interval_ym_text(interval: oracledb::OracleIntervalYM) -> String {
    let months = i64::from(interval.years()) * 12 + i64::from(interval.months());
    let sign = if months < 0 { '-' } else { '+' };
    let months = months.unsigned_abs();
    format!("{sign}{:02}-{:02}", months / 12, months % 12)
}

fn interval_ds_text(interval: oracledb::OracleIntervalDS) -> String {
    let micros = ((i64::from(interval.days()) * 24 + i64::from(interval.hours())) * 60 + i64::from(interval.minutes()))
        * 60_000_000
        + i64::from(interval.seconds()) * 1_000_000
        + i64::from(interval.nanoseconds()) / 1_000;
    let sign = if micros < 0 { '-' } else { '+' };
    let micros = micros.unsigned_abs();
    let days = micros / 86_400_000_000;
    let rest = micros % 86_400_000_000;
    format!(
        "{sign}{days:02} {:02}:{:02}:{:02}.{:06}",
        rest / 3_600_000_000,
        (rest / 60_000_000) % 60,
        (rest / 1_000_000) % 60,
        rest % 1_000_000
    )
}

fn json_text(value: &oracledb::JsonValue) -> String {
    use oracledb::JsonValue;
    match value {
        JsonValue::Null => "null".to_owned(),
        JsonValue::Boolean(flag) => flag.to_string(),
        JsonValue::Number(number) => number.to_string(),
        JsonValue::BinaryFloat(real) => float_text(f64::from(*real)),
        JsonValue::BinaryDouble(real) => float_text(*real),
        JsonValue::String(text) => serde_json::Value::String(text.clone()).to_string(),
        JsonValue::Raw(bytes) | JsonValue::JsonId(bytes) => {
            serde_json::Value::String(base64::engine::general_purpose::STANDARD.encode(bytes)).to_string()
        }
        JsonValue::Timestamp(stamp) => serde_json::Value::String(stamp.to_string()).to_string(),
        JsonValue::IntervalYM(interval) => serde_json::Value::String(interval_ym_text(*interval)).to_string(),
        JsonValue::IntervalDS(interval) => serde_json::Value::String(interval_ds_text(*interval)).to_string(),
        JsonValue::JsonArray(items) => {
            let items: Vec<String> = items.iter().map(json_text).collect();
            format!("[{}]", items.join(","))
        }
        JsonValue::JsonObject(object) => {
            let mut entries: Vec<(&String, &JsonValue)> = object.iter().collect();
            entries.sort_by(|left, right| left.0.cmp(right.0));
            let entries: Vec<String> = entries
                .iter()
                .map(|(key, value)| format!("{}:{}", serde_json::Value::String((*key).clone()), json_text(value)))
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        JsonValue::Vector(_) => "null".to_owned(),
    }
}

/// Statements whose result is a row count rather than a result set:
/// DML, DDL, DCL, transaction control and PL/SQL blocks. Everything
/// else is a query, so SELECT, WITH, TABLE and VALUES keep rows.
fn routes_to_exec(sql: &str) -> bool {
    matches!(
        leading_keyword(sql).as_str(),
        "INSERT"
            | "UPDATE"
            | "DELETE"
            | "MERGE"
            | "CREATE"
            | "ALTER"
            | "DROP"
            | "TRUNCATE"
            | "RENAME"
            | "GRANT"
            | "REVOKE"
            | "COMMENT"
            | "ANALYZE"
            | "AUDIT"
            | "NOAUDIT"
            | "COMMIT"
            | "ROLLBACK"
            | "SAVEPOINT"
            | "SET"
            | "LOCK"
            | "BEGIN"
            | "DECLARE"
            | "CALL"
            | "EXPLAIN"
    )
}

fn leading_keyword(sql: &str) -> String {
    let mut rest = sql;
    loop {
        rest = rest.trim_start_matches(|character: char| {
            character.is_whitespace() || character == '\u{feff}' || character == '(' || character == ';'
        });
        if let Some(after) = rest.strip_prefix("--") {
            match after.find(['\n', '\r']) {
                Some(end) => rest = &after[end + 1..],
                None => return String::new(),
            }
        } else if let Some(after) = rest.strip_prefix("/*") {
            match after.find("*/") {
                Some(end) => rest = &after[end + 2..],
                None => return String::new(),
            }
        } else {
            let end = rest
                .find(|character: char| !(character.is_ascii_alphanumeric() || matches!(character, '_' | '#' | '$')))
                .unwrap_or(rest.len());
            return rest[..end].to_ascii_uppercase();
        }
    }
}

fn trim_terminator(sql: &str) -> &str {
    sql.trim()
        .trim_end_matches('/')
        .trim_end_matches([';', ' ', '\t', '\r', '\n'])
}

fn plan_statement_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "TABLEPRO_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn quote_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// A session time zone Oracle accepts and nothing else: a region
/// name such as `Asia/Bangkok`, `UTC`, `DBTIMEZONE`, or an offset
/// such as `+07:00`. The value lands inside a quoted literal, so the
/// shape is checked rather than trusted.
fn valid_time_zone(time_zone: &str) -> bool {
    if let Some(offset) = time_zone.strip_prefix('+').or_else(|| time_zone.strip_prefix('-')) {
        let mut parts = offset.split(':');
        let hours = parts.next().unwrap_or_default();
        let minutes = parts.next().unwrap_or_default();
        return parts.next().is_none()
            && hours.len() == 2
            && minutes.len() == 2
            && hours.parse::<u32>().is_ok_and(|hours| hours <= 14)
            && minutes.parse::<u32>().is_ok_and(|minutes| minutes < 60);
    }
    !time_zone.is_empty()
        && time_zone.split('/').count() <= 3
        && time_zone.split('/').all(|segment| {
            !segment.is_empty()
                && segment.chars().next().is_some_and(|first| first.is_ascii_alphabetic())
                && segment
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '+' | '-'))
        })
}

/// The startup script as single statements. A PL/SQL block carries
/// its own semicolons, so the script is simple statements only, as
/// the form holds it.
fn startup_statements(script: &str) -> Vec<&str> {
    script
        .split(';')
        .map(str::trim)
        .filter(|statement| !statement.is_empty())
        .collect()
}

/// The ORA number an error carries, where it carries one.
pub(crate) fn ora_code(error: &DriverError) -> Option<i64> {
    let diagnostics = match error {
        DriverError::Server(diagnostics) | DriverError::LoginRefused(diagnostics) => diagnostics,
        DriverError::Auth { diagnostics } => diagnostics.as_deref()?,
        DriverError::ReadOnly(ReadOnlyRefusal::ServerRejected(diagnostics)) => diagnostics,
        _ => return None,
    };
    match &diagnostics.code {
        Some(ServerCode::Oracle { code }) => Some(i64::from(*code)),
        _ => None,
    }
}

/// The app shows the message as it came and may not show the code
/// beside it, so the ORA number travels inside the message.
fn ora_message(code: i64, message: &str) -> String {
    if code == 0 || message.starts_with("ORA-") {
        message.to_owned()
    } else {
        format!("ORA-{code:05}: {message}")
    }
}

/// A connect failure, worded with the phase it died in: the TCP
/// dial, the TNS handshake (where a listener may redirect the
/// client to another host and port), or authentication. The beta
/// client does not say which of the three, so the message names
/// the whole span and the I/O cause below narrows it.
fn map_connect_error(error: oracledb::Error) -> DriverError {
    map_error_during(
        error,
        Some("while connecting (TCP dial, TNS handshake or authentication)"),
    )
}

fn map_error(error: oracledb::Error) -> DriverError {
    map_error_during(error, None)
}

/// The cause chain the beta client's Display drops: a stream
/// failure prints only "stream operation failed", while the
/// `std::io::Error` underneath (refused, reset, EOF, unreachable,
/// with its OS error number) rides in `source()`. Without it a
/// listener that accepts telnet yet resets the handshake is
/// indistinguishable from a dead host.
fn cause_detail(error: &oracledb::Error) -> String {
    use std::error::Error as _;
    let mut parts = Vec::new();
    let mut source = error.source();
    while let Some(cause) = source {
        if let Some(io_error) = cause.downcast_ref::<std::io::Error>() {
            parts.push(io_detail(io_error));
        } else {
            parts.push(cause.to_string());
        }
        source = cause.source();
    }
    parts.dedup();
    if parts.is_empty() {
        String::new()
    } else {
        format!(": {}", parts.join(": "))
    }
}

/// One I/O failure in words that separate the network cases: a
/// refusal never reached a listener, a reset or EOF means the
/// peer accepted and then dropped the handshake (a redirect to
/// an unreachable address looks exactly like this), and an
/// unreachable route points at the redirect target or a firewall
/// between the two addresses.
fn io_detail(error: &std::io::Error) -> String {
    use std::io::ErrorKind;
    let hint = match error.kind() {
        ErrorKind::ConnectionRefused => "TCP connection refused; nothing is listening there, or a firewall rejected it",
        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe => {
            "the peer reset the connection; if telnet to the listener works, the listener may be redirecting to another host/port that resets or is unreachable, or the server process died during the handshake"
        }
        ErrorKind::UnexpectedEof => {
            "the peer closed the connection mid-handshake (EOF); if telnet to the listener works, check for a listener redirect to another host/port"
        }
        ErrorKind::TimedOut | ErrorKind::WouldBlock => {
            "the connection timed out; a firewall may be dropping the traffic, possibly to a redirect target"
        }
        ErrorKind::AddrNotAvailable | ErrorKind::NetworkUnreachable | ErrorKind::HostUnreachable => {
            "the address is unreachable; a listener redirect may point at an address this machine cannot route to"
        }
        ErrorKind::PermissionDenied => "the operating system or a firewall denied the connection",
        _ => "network I/O failed",
    };
    match error.raw_os_error() {
        Some(code) => format!("{hint} ({error}, OS error {code})"),
        None => format!("{hint} ({error})"),
    }
}

fn map_error_during(error: oracledb::Error, phase: Option<&str>) -> DriverError {
    use oracledb::ErrorKind;
    match error.kind() {
        ErrorKind::DbError(db_error) => {
            let code = i64::try_from(db_error.code()).unwrap_or(0);
            let diagnostics = ServerDiagnostics {
                code: (code != 0).then_some(ServerCode::Oracle {
                    code: i32::try_from(code).unwrap_or(0),
                }),
                message: ora_message(code, db_error.message()),
                position: u32::try_from(db_error.offset()).ok().filter(|offset| *offset > 0),
                ..ServerDiagnostics::default()
            };
            match code {
                // User requested cancel of current operation.
                1013 => DriverError::Cancelled,
                // Invalid username/password; logon denied.
                1017 => DriverError::Auth {
                    diagnostics: Some(Box::new(diagnostics)),
                },
                // The account is locked, the password has expired, or
                // the user lacks CREATE SESSION: typing the password
                // again cannot help.
                28000 | 28001 | 1045 => DriverError::LoginRefused(Box::new(diagnostics)),
                // A write inside a read-only transaction.
                1456 => DriverError::ReadOnly(ReadOnlyRefusal::ServerRejected(Box::new(diagnostics))),
                _ => DriverError::Server(Box::new(diagnostics)),
            }
        }
        ErrorKind::CallTimeoutExceeded => DriverError::Timeout {
            phase: TimeoutPhase::Statement,
            server_cancelled: true,
        },
        ErrorKind::DeadConnection | ErrorKind::NotConnected | ErrorKind::UnableToRecover => {
            DriverError::ConnectionLost {
                during: LossPhase::Statement,
            }
        }
        ErrorKind::TlsOperation => DriverError::Tls {
            failure: TlsFailure::Other,
            detail: format!("{error}{}", cause_detail(&error)),
        },
        ErrorKind::ServerVersionNotSupported => DriverError::Protocol(
            "the thin driver speaks to Oracle Database 12 and later; this server is older".to_owned(),
        ),
        ErrorKind::TnsAliasNotFound(alias, _) => DriverError::Protocol(format!(
            "the TNS alias {alias:?} was not found in tnsnames.ora; set TNS_ADMIN to the folder that holds it, or use the Long format"
        )),
        _ => DriverError::Protocol(format!(
            "Oracle thin driver: {error}{}{}",
            cause_detail(&error),
            phase.map(|phase| format!(" ({phase})")).unwrap_or_default()
        )),
    }
}
/// One bound value as a cell. The dialect wraps the marker in a
/// conversion where the text needs one, so the cell is plain text or
/// bytes here.
pub(crate) fn encode_parameter(parameter: &BoundParam) -> serde_json::Value {
    encode_value(parameter.value())
}

pub(crate) fn encode_value(value: &Value) -> serde_json::Value {
    match value {
        Value::Null | Value::Undecodable(_) => serde_json::Value::Null,
        Value::Bool(flag) => text(if *flag { "TRUE" } else { "FALSE" }),
        Value::Int32(integer) => text(&integer.to_string()),
        Value::Int(integer) => text(&integer.to_string()),
        Value::UInt(integer) => text(&integer.to_string()),
        Value::WideInt(integer) => text(&integer.to_string()),
        Value::Decimal(decimal) => text(&decimal.to_string()),
        Value::Float32(real) => text(&float_text(f64::from(*real))),
        Value::Float64(real) => text(&float_text(*real)),
        Value::Text(value) => text(value),
        Value::Json(json) => text(json.as_str()),
        Value::Other(other) => text(&other.text),
        Value::Bytes(bytes) => bytes_cell(bytes),
        Value::Uuid(uuid) => bytes_cell(uuid.as_bytes()),
        Value::Bits(bits) => bytes_cell(bits.as_bytes()),
        Value::Date(Temporal::Finite(date)) => text(&date.format("%Y-%m-%d").to_string()),
        Value::Timestamp(Temporal::Finite(stamp)) => text(&stamp.format("%Y-%m-%d %H:%M:%S%.f").to_string()),
        Value::TimestampTz(Temporal::Finite(stamp)) => {
            text(&stamp.to_datetime().format("%Y-%m-%d %H:%M:%S%.f %:z").to_string())
        }
        Value::Time(time) => text(&time.format(None)),
        Value::TimeTz(time) => text(&format!("{}{}", time.time.format(None), offset_text(time.offset))),
        Value::Interval(interval) => text(&interval_text(interval)),
        Value::Array(_) => {
            tablepro_core::export::value_to_text(value).map_or(serde_json::Value::Null, |value| text(&value))
        }
        Value::Date(_) | Value::Timestamp(_) | Value::TimestampTz(_) => serde_json::Value::Null,
    }
}

fn text(value: &str) -> serde_json::Value {
    serde_json::Value::String(value.to_owned())
}

fn bytes_cell(bytes: &[u8]) -> serde_json::Value {
    serde_json::json!({ "bytes": base64::engine::general_purpose::STANDARD.encode(bytes) })
}

fn float_text(real: f64) -> String {
    if real.is_nan() {
        "NaN".to_owned()
    } else if real.is_infinite() {
        if real.is_sign_negative() { "-Inf" } else { "Inf" }.to_owned()
    } else {
        real.to_string()
    }
}

fn offset_text(offset: chrono::FixedOffset) -> String {
    let seconds = offset.local_minus_utc();
    let sign = if seconds < 0 { '-' } else { '+' };
    let magnitude = seconds.unsigned_abs();
    format!("{sign}{:02}:{:02}", magnitude / 3600, (magnitude % 3600) / 60)
}

/// An interval as the text TO_YMINTERVAL or TO_DSINTERVAL reads. The
/// dialect inlines a literal where both halves are present, since one
/// marker cannot feed both conversions.
pub(crate) fn interval_text(interval: &SqlInterval) -> String {
    if interval.days == 0 && interval.microseconds == 0 {
        let years = interval.months / 12;
        let months = interval.months % 12;
        return format!("{years}-{months}");
    }
    let sign = if interval.days < 0 || interval.microseconds < 0 {
        "-"
    } else {
        ""
    };
    let days = interval.days.unsigned_abs();
    let micros = interval.microseconds.unsigned_abs();
    let hours = micros / 3_600_000_000;
    let minutes = (micros % 3_600_000_000) / 60_000_000;
    let seconds = (micros % 60_000_000) as f64 / 1_000_000.0;
    format!("{sign}{days} {hours:02}:{minutes:02}:{seconds:09.6}")
}

/// One cell as a value, read under the column's Oracle type. A
/// text the type cannot explain stays text rather than being lost.
pub(crate) fn decode_cell(cell: serde_json::Value, type_name: &str) -> Value {
    match cell {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Object(mut object) => object
            .remove("bytes")
            .and_then(|value| value.as_str().map(str::to_owned))
            .and_then(|value| base64::engine::general_purpose::STANDARD.decode(value).ok())
            .map_or(Value::Null, Value::Bytes),
        serde_json::Value::String(text) => decode_text(text, type_name),
        other => Value::Text(other.to_string()),
    }
}

fn decode_text(text: String, type_name: &str) -> Value {
    let text = repair_mojibake(text);
    let trimmed = text.trim();
    match kind_for(type_name) {
        ColumnKind::Integer(_) | ColumnKind::Decimal { .. } => number_value(trimmed).unwrap_or(Value::Text(text)),
        ColumnKind::Float(_) => float_value(trimmed).unwrap_or(Value::Text(text)),
        ColumnKind::Bool(_) => match trimmed.to_ascii_uppercase().as_str() {
            "TRUE" | "1" | "Y" => Value::Bool(true),
            "FALSE" | "0" | "N" => Value::Bool(false),
            _ => Value::Text(text),
        },
        ColumnKind::Timestamp { zone, .. } => {
            timestamp_value(trimmed, zone == tablepro_core::column::TemporalZone::Offset).unwrap_or(Value::Text(text))
        }
        ColumnKind::Date => chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
            .map(|date| Value::Date(Temporal::Finite(date)))
            .unwrap_or(Value::Text(text)),
        ColumnKind::Interval => interval_value(trimmed).unwrap_or(Value::Text(text)),
        ColumnKind::Json { .. } => JsonText::parse(text.clone()).map_or(Value::Text(text), Value::Json),
        ColumnKind::Other | ColumnKind::Composite | ColumnKind::Spatial => Value::Other(Box::new(OtherValue {
            type_name: type_name.trim().to_owned(),
            text,
        })),
        _ => Value::Text(text),
    }
}

/// Vietnamese text can arrive as CJK-looking mojibake when UTF-8 bytes were read as UTF-16BE
/// (an NCHAR form over a UTF-8 payload). Re-encoding to UTF-16BE bytes and reading them as UTF-8
/// restores it; the repair only fires when that round trip is exact and yields Vietnamese or
/// plain Latin text, so real CJK data is left alone.
pub(crate) fn repair_mojibake(text: String) -> String {
    if !text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
        return text;
    }
    let bytes: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
    let Ok(restored) = std::str::from_utf8(&bytes).map(|text| text.trim_end_matches('\0')) else {
        return text;
    };
    let vietnamese = restored.chars().any(|c| {
        matches!(c, 'à'..='ỹ' | 'À'..='Ỹ' | 'đ' | 'Đ')
    });
    if vietnamese && !restored.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) {
        restored.to_owned()
    } else {
        text
    }
}

fn number_value(text: &str) -> Option<Value> {
    if let Ok(integer) = text.parse::<i64>() {
        return Some(Value::Int(integer));
    }
    if let Ok(decimal) = text.parse::<SqlDecimal>() {
        return Some(Value::Decimal(decimal));
    }
    text.parse::<f64>()
        .ok()
        .filter(|real| real.is_finite())
        .map(Value::Float64)
}

fn float_value(text: &str) -> Option<Value> {
    match text {
        "Inf" | "Infinity" | "+Inf" => Some(Value::Float64(f64::INFINITY)),
        "-Inf" | "-Infinity" => Some(Value::Float64(f64::NEG_INFINITY)),
        "NaN" => Some(Value::Float64(f64::NAN)),
        _ => text.parse::<f64>().ok().map(Value::Float64),
    }
}

fn timestamp_value(text: &str, with_zone: bool) -> Option<Value> {
    if with_zone {
        if let Ok(stamp) = chrono::DateTime::parse_from_rfc3339(text) {
            return Some(Value::TimestampTz(Temporal::Finite(
                tablepro_core::value::OffsetTimestamp::from_datetime(stamp),
            )));
        }
        for format in [
            "%Y-%m-%d %H:%M:%S%.f %:z",
            "%Y-%m-%dT%H:%M:%S%.f%:z",
            "%Y-%m-%d %H:%M:%S %:z",
        ] {
            if let Ok(stamp) = chrono::DateTime::parse_from_str(text, format) {
                return Some(Value::TimestampTz(Temporal::Finite(
                    tablepro_core::value::OffsetTimestamp::from_datetime(stamp),
                )));
            }
        }
        return None;
    }
    for format in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
    ] {
        if let Ok(stamp) = chrono::NaiveDateTime::parse_from_str(text, format) {
            return Some(Value::Timestamp(Temporal::Finite(stamp)));
        }
    }
    chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .and_then(|date| date.and_hms_opt(0, 0, 0))
        .map(|stamp| Value::Timestamp(Temporal::Finite(stamp)))
}

/// An interval in ISO 8601, or as Oracle writes one: `+01-02` for
/// year-month, `+01 02:03:04.500000` for day-second.
fn interval_value(text: &str) -> Option<Value> {
    if let Ok(interval) = text.parse::<SqlInterval>() {
        return Some(Value::Interval(interval));
    }
    let (sign, rest) = match text.strip_prefix('-') {
        Some(rest) => (-1i32, rest),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    };
    if let Some((years, months)) = rest.split_once('-') {
        if !rest.contains(' ') {
            let months = years.parse::<i32>().ok()? * 12 + months.parse::<i32>().ok()?;
            return Some(Value::Interval(SqlInterval {
                months: sign * months,
                days: 0,
                microseconds: 0,
            }));
        }
    }
    let (days, time) = rest.split_once(' ')?;
    let mut parts = time.split(':');
    let hours: i64 = parts.next()?.parse().ok()?;
    let minutes: i64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    let microseconds = ((hours * 3600 + minutes * 60) as f64 + seconds) * 1_000_000.0;
    Some(Value::Interval(SqlInterval {
        months: 0,
        days: sign * days.parse::<i32>().ok()?,
        microseconds: i64::from(sign) * microseconds.round() as i64,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> ConnectConfig {
        ConnectConfig {
            host: "db.example".to_owned(),
            port: 15211,
            username: "hr".to_owned(),
            password: "secret".to_owned(),
            service_name: String::new(),
            sid: String::new(),
            role: "normal".to_owned(),
            schema: "HR".to_owned(),
            tls_mode: "disabled".to_owned(),
            ca_certificate_path: String::new(),
            connect_timeout_seconds: 30.0,
            connect_string: String::new(),
            read_only: false,
            time_zone: String::new(),
            startup_script: String::new(),
            keep_alive_seconds: 0,
            auto_disconnect_seconds: 0,
            transaction_control: "auto".to_owned(),
        }
    }

    #[test]
    fn a_sid_descriptor_keeps_host_and_port() {
        let mut config = config();
        config.sid = "portal1".to_owned();
        assert_eq!(
            connect_string(&config),
            "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=db.example)(PORT=15211))(CONNECT_DATA=(SID=portal1)))"
        );
        assert_eq!(
            config.describe(),
            "thin driver, host db.example port 15211, SID portal1"
        );
    }

    #[test]
    fn an_ora_message_keeps_its_number() {
        assert_eq!(
            ora_message(2003, "invalid USERENV parameter"),
            "ORA-02003: invalid USERENV parameter"
        );
        assert_eq!(
            ora_message(2003, "ORA-02003: invalid USERENV parameter"),
            "ORA-02003: invalid USERENV parameter"
        );
        assert_eq!(ora_message(0, "no code"), "no code");
    }

    #[test]
    fn a_stream_failure_keeps_its_io_cause() {
        // The beta Display alone is "stream operation failed"; the
        // reset and its OS number must reach the person.
        #[cfg(windows)]
        let error = oracledb::Error::from(std::io::Error::from_raw_os_error(10054));
        #[cfg(not(windows))]
        let error = oracledb::Error::from(std::io::Error::from_raw_os_error(104));
        let DriverError::Protocol(message) = map_connect_error(error) else {
            panic!("a stream failure maps to Protocol");
        };
        assert!(message.contains("stream operation failed"), "{message}");
        assert!(message.contains("reset"), "{message}");
        #[cfg(windows)]
        assert!(message.contains("10054"), "{message}");
        #[cfg(not(windows))]
        assert!(message.contains("104"), "{message}");
        assert!(message.contains("TNS handshake"), "{message}");
    }

    #[test]
    fn a_refusal_and_an_eof_read_differently() {
        let refused = oracledb::Error::from(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            "refused",
        ));
        let DriverError::Protocol(message) = map_error(refused) else {
            panic!("a refusal maps to Protocol");
        };
        assert!(message.contains("connection refused"), "{message}");
        let eof = oracledb::Error::from(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "eof",
        ));
        let DriverError::Protocol(message) = map_error(eof) else {
            panic!("an EOF maps to Protocol");
        };
        assert!(message.contains("EOF"), "{message}");
    }

    #[test]
    fn a_service_descriptor_is_not_a_sid() {
        let mut config = config();
        config.service_name = "ORCLPDB1".to_owned();
        config.tls_mode = "verifyIdentity".to_owned();
        assert_eq!(
            connect_string(&config),
            "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCPS)(HOST=db.example)(PORT=15211))(CONNECT_DATA=(SERVICE_NAME=ORCLPDB1)))"
        );
    }

    #[test]
    fn a_spec_connect_string_passes_through_whole() {
        let mut config = config();
        config.connect_string = "ORCLPDB".to_owned();
        assert_eq!(connect_string(&config), "ORCLPDB");
    }

    #[test]
    fn statements_route_by_their_leading_keyword() {
        for sql in [
            "SELECT 1 FROM DUAL",
            "  -- note\n WITH t AS (SELECT 1 FROM DUAL) SELECT * FROM t",
            "(SELECT 1 FROM DUAL)",
        ] {
            assert!(!routes_to_exec(sql), "{sql}");
        }
        for sql in [
            "INSERT INTO t VALUES (1)",
            "begin dbms_output.put_line('x'); end;",
            "/* note */ ALTER SESSION SET CURRENT_SCHEMA = HR",
            "SET TRANSACTION READ ONLY",
        ] {
            assert!(routes_to_exec(sql), "{sql}");
        }
    }

    #[test]
    fn a_time_zone_is_a_region_or_an_offset() {
        for time_zone in [
            "Asia/Bangkok",
            "UTC",
            "DBTIMEZONE",
            "America/Argentina/Buenos_Aires",
            "+07:00",
            "-05:30",
        ] {
            assert!(valid_time_zone(time_zone), "{time_zone}");
        }
        for time_zone in [
            "",
            "Asia/Bangkok'; DROP TABLE t; --",
            "+7:00",
            "+15:00",
            "Asia//Bangkok",
            "07:00",
        ] {
            assert!(!valid_time_zone(time_zone), "{time_zone}");
        }
    }

    #[test]
    fn a_startup_script_splits_into_statements() {
        assert_eq!(
            startup_statements(
                "ALTER SESSION SET NLS_DATE_FORMAT='YYYY-MM-DD';\n ALTER SESSION SET TIME_ZONE='+07:00';"
            ),
            vec![
                "ALTER SESSION SET NLS_DATE_FORMAT='YYYY-MM-DD'",
                "ALTER SESSION SET TIME_ZONE='+07:00'"
            ]
        );
        assert!(startup_statements("  ; ").is_empty());
    }

    #[test]
    fn cell_decodes_under_its_oracle_type() {
        assert_eq!(decode_cell(serde_json::Value::Null, "NUMBER"), Value::Null);
        assert_eq!(
            decode_cell(serde_json::json!({"bytes": "AAEC"}), "BLOB"),
            Value::Bytes(vec![0, 1, 2])
        );
        assert_eq!(
            decode_cell(serde_json::Value::String("42".to_owned()), "NUMBER(10,0)"),
            Value::Int(42)
        );
        assert!(matches!(
            decode_cell(serde_json::Value::String("12345678901234567890.5".to_owned()), "NUMBER"),
            Value::Decimal(_)
        ));
        assert_eq!(
            decode_cell(serde_json::Value::String("TRUE".to_owned()), "BOOLEAN"),
            Value::Bool(true)
        );
        assert!(matches!(
            decode_cell(serde_json::Value::String("2024-01-02T03:04:05".to_owned()), "DATE"),
            Value::Timestamp(_)
        ));
        assert!(matches!(
            decode_cell(
                serde_json::Value::String("2024-01-02T03:04:05Z".to_owned()),
                "TIMESTAMP(6) WITH TIME ZONE"
            ),
            Value::TimestampTz(_)
        ));
        assert_eq!(
            decode_cell(serde_json::Value::String("+01-02".to_owned()), "INTERVAL YEAR TO MONTH"),
            Value::Interval(SqlInterval {
                months: 14,
                days: 0,
                microseconds: 0
            })
        );
        assert_eq!(
            decode_cell(
                serde_json::Value::String("+01 02:03:04.500000".to_owned()),
                "INTERVAL DAY TO SECOND"
            ),
            Value::Interval(SqlInterval {
                months: 0,
                days: 1,
                microseconds: 7_384_500_000
            })
        );
        assert_eq!(
            decode_cell(serde_json::Value::String("hello".to_owned()), "VARCHAR2(10)"),
            Value::Text("hello".to_owned())
        );
    }

    #[test]
    fn vietnamese_mojibake_from_utf16be_misread_is_repaired() {
        // The bytes of the Vietnamese text read as UTF-16BE, as an NCHAR form over UTF-8 gives.
        let original = "Biển ngoại giao";
        let bytes = original.as_bytes();
        let units: Vec<u16> = bytes
            .chunks(2)
            .map(|pair| u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]))
            .collect();
        let mojibake = String::from_utf16_lossy(&units);
        assert_eq!(repair_mojibake(mojibake), original);
        assert_eq!(repair_mojibake("中文名字".to_owned()), "中文名字");
        assert_eq!(repair_mojibake("Nguyễn Văn A".to_owned()), "Nguyễn Văn A");
    }
}
