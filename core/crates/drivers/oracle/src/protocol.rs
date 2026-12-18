//! The helper process and its framed protocol, shared with the HANA
//! bridge: `u32 length | u64 id | u8 code | JSON body`, big-endian.
//! Opcodes: 1 open, 2 connect, 3 execute, 4 explain, 5 ping, 6 cancel,
//! 7 close, 8 open cursor, 9 fetch, 10 close cursor. A cell is null, a
//! string, or `{"bytes":"<base64>"}`; numbers and dates travel as ISO
//! text so a NUMBER keeps every digit.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use base64::Engine;
use serde::{Deserialize, Serialize};
use tablepro_core::column::ColumnKind;
use tablepro_core::statement::BoundParam;
use tablepro_core::value::{JsonText, OtherValue, SqlDecimal, SqlInterval, Temporal, Value};
use tablepro_core::{DriverError, LossPhase, ReadOnlyRefusal, ServerCode, ServerDiagnostics, TimeoutPhase, TlsFailure};
use tablepro_process::{Inherit, Program, ProgramError, tokio_command};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio_util::sync::CancellationToken;

use crate::types::kind_for;

const PROTOCOL_VERSION: u64 = 2;
const MAX_REPLY_BODY_LENGTH: u32 = i32::MAX as u32;
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long past its deadline a call waits for the helper to confirm a
/// cancel before the session is given up as lost.
const CANCEL_GRACE: Duration = Duration::from_secs(5);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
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
    pub tls_server_name: String,
    pub ca_certificate_path: String,
    pub client_certificate_path: String,
    pub client_key_path: String,
    pub connect_timeout_seconds: f64,
}

pub(crate) struct OracleClient {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    session: u64,
    next_frame: u64,
    next_operation: u64,
    pub server_version: String,
    pub current_schema: String,
    pub connection_id: i64,
    dead: bool,
}

#[derive(Deserialize)]
struct Greeting {
    protocol: u64,
}
#[derive(Deserialize)]
struct Opened {
    session: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connected {
    #[serde(default)]
    server_version: String,
    #[serde(default)]
    current_schema: String,
    #[serde(default)]
    connection_id: i64,
}

#[derive(Serialize)]
struct EmptyRequest {}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExecuteRequest<'a> {
    sql: &'a str,
    parameters: Option<&'a [serde_json::Value]>,
    row_cap: u64,
    timeout_seconds: f64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExplainRequest<'a> {
    sql: &'a str,
    timeout_seconds: f64,
}

#[derive(Serialize)]
struct OperationRequest<'a, T> {
    session: u64,
    operation: u64,
    request: &'a T,
}

#[derive(Serialize)]
struct OperationControl {
    session: u64,
    operation: u64,
}

#[derive(Deserialize)]
struct Failure {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    code: i64,
    #[serde(default)]
    position: i64,
    #[serde(default)]
    message: String,
    #[serde(default)]
    parameter: i64,
    #[serde(default)]
    expected: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Envelope {
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub column_type_names: Vec<String>,
    #[serde(default)]
    #[serde(rename = "columnClassifications")]
    pub _column_classifications: Vec<Option<String>>,
    #[serde(default)]
    pub rows: Vec<Vec<serde_json::Value>>,
    #[serde(default)]
    pub rows_affected: i64,
    #[serde(default)]
    pub has_result_set: bool,
    #[serde(default)]
    #[serde(rename = "executionTime")]
    pub _execution_time: f64,
    #[serde(default)]
    pub is_truncated: bool,
    #[serde(default)]
    #[serde(rename = "truncatedLobCount")]
    pub _truncated_lob_count: u64,
    #[serde(default)]
    pub session_lost: bool,
    #[serde(default)]
    pub dbms_output: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CursorOpened {
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub column_type_names: Vec<String>,
    #[serde(default)]
    #[serde(rename = "columnClassifications")]
    pub _column_classifications: Vec<Option<String>>,
    #[serde(default)]
    pub rows: Vec<Vec<serde_json::Value>>,
    #[serde(default)]
    pub rows_affected: i64,
    #[serde(default)]
    pub has_result_set: bool,
    #[serde(default)]
    #[serde(rename = "truncatedLobCount")]
    pub _truncated_lob_count: u64,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub session_lost: bool,
    #[serde(default)]
    pub dbms_output: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CursorBatch {
    #[serde(default)]
    pub rows: Vec<Vec<serde_json::Value>>,
    #[serde(default)]
    #[serde(rename = "truncatedLobCount")]
    pub _truncated_lob_count: u64,
    #[serde(default)]
    pub done: bool,
    #[serde(default)]
    pub session_lost: bool,
}

impl OracleClient {
    pub async fn connect(config: ConnectConfig) -> Result<Self, DriverError> {
        let helper = Program::absolute(helper_path()?).map_err(launch_error)?;
        let mut child = tokio_command(&helper, Inherit::All)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(io_error)?;
        let input = child
            .stdin
            .take()
            .ok_or_else(|| DriverError::Protocol("Oracle helper stdin is unavailable".to_owned()))?;
        let output = child
            .stdout
            .take()
            .ok_or_else(|| DriverError::Protocol("Oracle helper stdout is unavailable".to_owned()))?;
        let mut client = Self {
            child,
            input,
            output: BufReader::new(output),
            session: 0,
            next_frame: 1,
            next_operation: 1,
            server_version: String::new(),
            current_schema: String::new(),
            connection_id: 0,
            dead: false,
        };
        let (id, code, body) = client.read_frame().await?;
        let greeting: Greeting = serde_json::from_slice(&body).map_err(json_error)?;
        if id != 0 || code != 0 || greeting.protocol != PROTOCOL_VERSION {
            return Err(DriverError::Protocol("incompatible Oracle helper handshake".to_owned()));
        }
        let opened: Opened = client.call(1, &config).await?;
        client.session = opened.session;
        let connected: Connected = client.operation(2, &EmptyRequest {}).await?;
        client.server_version = connected.server_version;
        client.current_schema = connected.current_schema;
        client.connection_id = connected.connection_id;
        Ok(client)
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

    pub async fn execute(
        &mut self,
        sql: &str,
        parameters: Option<&[serde_json::Value]>,
        row_cap: u64,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<Envelope, DriverError> {
        self.ensure_alive()?;
        let request = ExecuteRequest {
            sql,
            parameters,
            row_cap,
            timeout_seconds: timeout.map_or(0.0, |timeout| timeout.as_secs_f64()),
        };
        let envelope: Envelope = self.cancellable_operation(3, &request, timeout, cancel).await?;
        self.note_session(envelope.session_lost);
        Ok(envelope)
    }

    pub async fn explain(
        &mut self,
        sql: &str,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<Envelope, DriverError> {
        self.ensure_alive()?;
        let request = ExplainRequest {
            sql,
            timeout_seconds: timeout.map_or(0.0, |timeout| timeout.as_secs_f64()),
        };
        let envelope: Envelope = self.cancellable_operation(4, &request, timeout, cancel).await?;
        self.note_session(envelope.session_lost);
        Ok(envelope)
    }

    pub async fn open_cursor(
        &mut self,
        sql: &str,
        parameters: Option<&[serde_json::Value]>,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<CursorOpened, DriverError> {
        self.ensure_alive()?;
        let request = ExecuteRequest {
            sql,
            parameters,
            row_cap: 0,
            timeout_seconds: timeout.map_or(0.0, |timeout| timeout.as_secs_f64()),
        };
        let opened: CursorOpened = self.cancellable_operation(8, &request, timeout, cancel).await?;
        self.note_session(opened.session_lost);
        Ok(opened)
    }

    pub async fn fetch(&mut self, cancel: &CancellationToken) -> Result<CursorBatch, DriverError> {
        self.ensure_alive()?;
        let batch: CursorBatch = self.cancellable_operation(9, &EmptyRequest {}, None, cancel).await?;
        self.note_session(batch.session_lost);
        Ok(batch)
    }

    pub async fn close_cursor(&mut self) {
        if self.dead {
            return;
        }
        let cancel = CancellationToken::new();
        let result: Result<serde_json::Value, DriverError> = self
            .cancellable_operation(10, &EmptyRequest {}, Some(CANCEL_GRACE), &cancel)
            .await;
        if let Ok(reply) = result {
            self.note_session(reply.get("sessionLost").and_then(serde_json::Value::as_bool) == Some(true));
        }
    }

    pub async fn ping(&mut self, timeout: Option<Duration>, cancel: &CancellationToken) -> Result<(), DriverError> {
        self.ensure_alive()?;
        let _: serde_json::Value = self.cancellable_operation(5, &EmptyRequest {}, timeout, cancel).await?;
        Ok(())
    }

    pub async fn close(&mut self) {
        if !self.dead {
            // Close takes no reply; the helper exits on stdin EOF.
            let control = OperationControl {
                session: self.session,
                operation: self.next_operation,
            };
            self.next_operation += 1;
            let _ = write_frame(&mut self.input, self.next_frame, 7, &control).await;
            self.next_frame += 1;
        }
        self.dead = true;
        let _ = self.input.shutdown().await;
        if tokio::time::timeout(CLOSE_TIMEOUT, self.child.wait()).await.is_err() {
            let _ = self.child.start_kill();
        }
    }

    fn note_session(&mut self, session_lost: bool) {
        if session_lost {
            self.dead = true;
        }
    }

    async fn operation<T: for<'de> Deserialize<'de>>(
        &mut self,
        opcode: u8,
        request: &impl Serialize,
    ) -> Result<T, DriverError> {
        let operation = self.next_operation;
        self.next_operation += 1;
        let body = OperationRequest {
            session: self.session,
            operation,
            request,
        };
        self.call(opcode, &body).await
    }

    async fn cancellable_operation<T: for<'de> Deserialize<'de>>(
        &mut self,
        opcode: u8,
        request: &impl Serialize,
        timeout: Option<Duration>,
        cancel: &CancellationToken,
    ) -> Result<T, DriverError> {
        let operation = self.next_operation;
        self.next_operation += 1;
        let body = OperationRequest {
            session: self.session,
            operation,
            request,
        };
        let id = write_frame(&mut self.input, self.next_frame, opcode, &body).await?;
        self.next_frame += 1;

        let deadline = timeout.map(|timeout| tokio::time::Instant::now() + timeout + CANCEL_GRACE);
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                self.cancel_and_drain(operation, id).await;
                Err(DriverError::Cancelled)
            }
            () = sleep_until(deadline) => {
                self.cancel_and_drain(operation, id).await;
                Err(DriverError::Timeout {
                    phase: TimeoutPhase::Statement,
                    server_cancelled: !self.dead,
                })
            }
            result = read_reply(&mut self.output, id) => {
                if matches!(result, Err(DriverError::ConnectionLost { .. } | DriverError::Protocol(_))) {
                    self.dead = true;
                }
                result
            }
        }
    }

    /// Tell the helper to stop the operation and read its reply, so the
    /// next call does not meet a frame meant for this one. A helper
    /// that does not answer within the grace is given up.
    async fn cancel_and_drain(&mut self, operation: u64, id: u64) {
        let control = OperationControl {
            session: self.session,
            operation,
        };
        if write_frame(&mut self.input, self.next_frame, 6, &control)
            .await
            .is_err()
        {
            self.dead = true;
            return;
        }
        self.next_frame += 1;
        match tokio::time::timeout(CANCEL_GRACE, read_reply::<serde_json::Value>(&mut self.output, id)).await {
            Ok(Ok(_)) | Ok(Err(DriverError::Cancelled | DriverError::Server(_))) => {}
            _ => self.dead = true,
        }
    }

    async fn call<T: for<'de> Deserialize<'de>>(
        &mut self,
        opcode: u8,
        body: &impl Serialize,
    ) -> Result<T, DriverError> {
        let id = write_frame(&mut self.input, self.next_frame, opcode, body).await?;
        self.next_frame += 1;
        let result = read_reply(&mut self.output, id).await;
        if matches!(
            result,
            Err(DriverError::ConnectionLost { .. } | DriverError::Protocol(_))
        ) {
            self.dead = true;
        }
        result
    }

    async fn read_frame(&mut self) -> Result<(u64, u8, Vec<u8>), DriverError> {
        read_frame(&mut self.output).await
    }
}

async fn sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

async fn write_frame(
    input: &mut (impl AsyncWrite + Unpin),
    id: u64,
    opcode: u8,
    body: &impl Serialize,
) -> Result<u64, DriverError> {
    let body = serde_json::to_vec(body).map_err(json_error)?;
    let length = u32::try_from(body.len())
        .map_err(|_| DriverError::Protocol("Oracle helper request is too large".to_owned()))?;
    input.write_u32(length).await.map_err(io_error)?;
    input.write_u64(id).await.map_err(io_error)?;
    input.write_u8(opcode).await.map_err(io_error)?;
    input.write_all(&body).await.map_err(io_error)?;
    input.flush().await.map_err(io_error)?;
    Ok(id)
}

async fn read_frame(output: &mut (impl AsyncRead + Unpin)) -> Result<(u64, u8, Vec<u8>), DriverError> {
    let length = output.read_u32().await.map_err(io_error)?;
    if length > MAX_REPLY_BODY_LENGTH {
        return Err(DriverError::Protocol(format!(
            "Oracle helper reply is too large: {length} bytes"
        )));
    }
    let id = output.read_u64().await.map_err(io_error)?;
    let code = output.read_u8().await.map_err(io_error)?;
    let mut body = vec![0; length as usize];
    output.read_exact(&mut body).await.map_err(io_error)?;
    Ok((id, code, body))
}

async fn read_reply<T: for<'de> Deserialize<'de>>(
    output: &mut (impl AsyncRead + Unpin),
    expected_id: u64,
) -> Result<T, DriverError> {
    let (reply_id, status, reply) = read_frame(output).await?;
    if reply_id != expected_id {
        return Err(DriverError::Protocol(format!(
            "unexpected Oracle helper reply {reply_id}"
        )));
    }
    if status == 1 {
        let failure: Failure = serde_json::from_slice(&reply).map_err(json_error)?;
        return Err(map_failure(failure));
    }
    if status != 0 {
        return Err(DriverError::Protocol(format!("unknown Oracle helper status {status}")));
    }
    serde_json::from_slice(&reply).map_err(json_error)
}

fn diagnostics(failure: &Failure) -> ServerDiagnostics {
    ServerDiagnostics {
        code: (failure.code != 0).then_some(ServerCode::Oracle {
            code: failure.code as i32,
        }),
        message: failure.message.clone(),
        position: u32::try_from(failure.position).ok().filter(|position| *position > 0),
        ..ServerDiagnostics::default()
    }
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

fn map_failure(failure: Failure) -> DriverError {
    match failure.kind.as_str() {
        "cancelled" => DriverError::Cancelled,
        "timeout" => DriverError::Timeout {
            phase: TimeoutPhase::Statement,
            server_cancelled: true,
        },
        "connectionLost" => DriverError::ConnectionLost {
            during: LossPhase::Statement,
        },
        "closed" => DriverError::ConnectionLost {
            during: LossPhase::Idle,
        },
        "parameter" => DriverError::Protocol(format!(
            "Oracle helper refused parameter {}: expected {} {}",
            failure.parameter, failure.expected, failure.message
        )),
        "tls" => DriverError::Tls {
            failure: match failure.code {
                1 => TlsFailure::UnknownIssuer,
                2 => TlsFailure::NameMismatch,
                4 => TlsFailure::ClientIdentityInvalid,
                _ => TlsFailure::Other,
            },
            detail: failure.message,
        },
        "configuration" => DriverError::Protocol(format!("Oracle helper configuration: {}", failure.message)),
        "server" | "connect" => map_server_failure(&failure),
        _ => DriverError::Protocol(format!("Oracle helper {} error: {}", failure.kind, failure.message)),
    }
}

fn map_server_failure(failure: &Failure) -> DriverError {
    match failure.code {
        // User requested cancel of current operation.
        1013 => DriverError::Cancelled,
        // Invalid username/password; logon denied.
        1017 => DriverError::Auth {
            diagnostics: Some(Box::new(diagnostics(failure))),
        },
        // The account is locked, the password has expired, or the user
        // lacks CREATE SESSION: typing the password again cannot help.
        28000 | 28001 | 1045 => DriverError::LoginRefused(Box::new(diagnostics(failure))),
        // A write inside a read-only transaction.
        1456 => DriverError::ReadOnly(ReadOnlyRefusal::ServerRejected(Box::new(diagnostics(failure)))),
        _ => DriverError::Server(Box::new(diagnostics(failure))),
    }
}

fn helper_path() -> Result<PathBuf, DriverError> {
    if let Some(path) = std::env::var_os("TABLEPRO_ORACLE_HELPER") {
        return Ok(path.into());
    }
    let mut path = std::env::current_exe().map_err(io_error)?;
    path.set_file_name(if cfg!(windows) {
        "tablepro-oracle-helper.exe"
    } else {
        "tablepro-oracle-helper"
    });
    Ok(path)
}

fn io_error(error: std::io::Error) -> DriverError {
    match error.kind() {
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset => {
            DriverError::ConnectionLost {
                during: LossPhase::Statement,
            }
        }
        _ => DriverError::Protocol(format!("Oracle helper I/O: {error}")),
    }
}
fn launch_error(error: ProgramError) -> DriverError {
    DriverError::Protocol(format!("Oracle helper launch: {error}"))
}
fn json_error(error: serde_json::Error) -> DriverError {
    DriverError::Protocol(format!("Oracle helper JSON: {error}"))
}

/// One bound value as a helper cell. The dialect wraps the marker in a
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

/// One helper cell as a value, read under the column's Oracle type. A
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
    use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

    use super::*;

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
                serde_json::Value::String("2024-01-02T03:04:05+07:00".to_owned()),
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
    fn failure_kinds_map_to_driver_errors() {
        let server = map_failure(Failure {
            kind: "server".to_owned(),
            code: 942,
            position: 15,
            message: "ORA-00942: table or view does not exist".to_owned(),
            parameter: 0,
            expected: String::new(),
        });
        assert_eq!(ora_code(&server), Some(942));
        assert!(matches!(server, DriverError::Server(_)));

        let auth = map_failure(Failure {
            kind: "server".to_owned(),
            code: 1017,
            position: 0,
            message: "ORA-01017".to_owned(),
            parameter: 0,
            expected: String::new(),
        });
        assert!(matches!(auth, DriverError::Auth { .. }));
    }

    #[tokio::test]
    async fn frame_round_trip_uses_expected_header_and_body() {
        let (mut writer, mut reader) = duplex(256);
        let body = ExecuteRequest {
            sql: "SELECT 1 FROM DUAL",
            parameters: None,
            row_cap: 10,
            timeout_seconds: 5.0,
        };

        assert_eq!(write_frame(&mut writer, 7, 3, &body).await.unwrap(), 7);
        let length = reader.read_u32().await.unwrap();
        assert_eq!(reader.read_u64().await.unwrap(), 7);
        assert_eq!(reader.read_u8().await.unwrap(), 3);
        let mut encoded = vec![0; length as usize];
        reader.read_exact(&mut encoded).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&encoded).unwrap(),
            serde_json::from_str::<serde_json::Value>(
                r#"{"sql":"SELECT 1 FROM DUAL","parameters":null,"rowCap":10,"timeoutSeconds":5.0}"#
            )
            .unwrap()
        );
    }

    #[tokio::test]
    async fn reply_rejects_an_unexpected_frame_id() {
        let (mut writer, mut reader) = duplex(128);
        let reply = br#"{"ok":true}"#.to_vec();
        writer.write_u32(reply.len() as u32).await.unwrap();
        writer.write_u64(9).await.unwrap();
        writer.write_u8(0).await.unwrap();
        writer.write_all(&reply).await.unwrap();

        let error = read_reply::<serde_json::Value>(&mut reader, 8).await.unwrap_err();
        assert!(error.to_string().contains("unexpected Oracle helper reply 9"));
    }
}
