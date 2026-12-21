use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tablepro_core::plan::{ExplainStep, ExplainVariant};
use tablepro_core::sql_syntax::{StatementAccess, statement_access};
use tablepro_core::{
    CallOptions, DriverError, EditorSession, EditorSessionId, EditorSessionState, EditorSessionStatus, LossPhase,
    ReadEmitter, ReadOnlyRefusal, ResultEvent, ResultSink, RunEnd, RunOptions, RunSummary, TransactionState, UserSql,
};
use tokio::sync::Mutex;

use crate::connection::{decode_rows, result_columns, send_notices};
use crate::dialect::{GRAMMAR, quote};
use crate::protocol::{Envelope, OracleClient};
use crate::relay::Relay;

const TXN_IDLE: u8 = 0;
const TXN_OPEN: u8 = 1;
const TXN_UNKNOWN: u8 = 2;

pub(crate) struct OracleEditorSession {
    id: EditorSessionId,
    client: Arc<Mutex<OracleClient>>,
    // Held so the SSH relay this session dialled outlives the
    // connection object where that goes first; the connection's own
    // close stops it either way.
    _relay: Option<Arc<Relay>>,
    status: Arc<EditorSessionStatus>,
    read_only: bool,
    // The spec's transaction control: auto commits after each write
    // statement, manual leaves the transaction to Commit/Roll back.
    auto_commit: bool,
    statement_timeout: Option<Duration>,
    current_schema: Mutex<String>,
    transaction: Arc<AtomicU8>,
}

impl OracleEditorSession {
    pub(crate) fn new(
        client: OracleClient,
        relay: Option<Arc<Relay>>,
        read_only: bool,
        auto_commit: bool,
        statement_timeout: Option<Duration>,
        current_schema: String,
    ) -> Self {
        Self {
            id: EditorSessionId::new(),
            client: Arc::new(Mutex::new(client)),
            _relay: relay,
            status: Arc::new(EditorSessionStatus::new()),
            read_only,
            auto_commit,
            statement_timeout,
            current_schema: Mutex::new(current_schema),
            transaction: Arc::new(AtomicU8::new(TXN_IDLE)),
        }
    }

    fn tracked_state(&self) -> TransactionState {
        match self.transaction.load(Ordering::SeqCst) {
            TXN_OPEN => TransactionState::InTransaction,
            TXN_UNKNOWN => TransactionState::Unknown,
            _ => TransactionState::Idle,
        }
    }
}

#[async_trait]
impl EditorSession for OracleEditorSession {
    fn id(&self) -> EditorSessionId {
        self.id
    }
    fn state(&self) -> EditorSessionState {
        self.status.state()
    }

    async fn run(
        &self,
        sql: UserSql,
        options: RunOptions,
        sink: Box<dyn ResultSink>,
    ) -> Result<RunSummary, DriverError> {
        self.status.begin()?;
        if self.read_only && !reads_only(sql.as_str()) {
            self.status.finish();
            return Ok(RunSummary {
                elapsed: Duration::ZERO,
                end: RunEnd::Failed(DriverError::ReadOnly(ReadOnlyRefusal::ClientGuard)),
                transaction_state: self.tracked_state(),
            });
        }
        let guard = options.cancel.clone().drop_guard();
        let client = self.client.clone();
        let status = self.status.clone();
        let transaction = self.transaction.clone();
        let auto_commit = self.auto_commit;
        let timeout = effective_timeout(self.statement_timeout, options.deadline);
        let running = tokio::spawn(async move {
            let started = Instant::now();
            let mut sink = sink;
            let text = strip_terminator(sql.as_str());
            // The lock is held across the auto-commit so no other call
            // on this session can slip between the write and its commit.
            let mut session = client.lock().await;
            let mut result = session
                .execute(
                    &text,
                    None,
                    options.row_limit.get().saturating_add(1),
                    timeout,
                    &options.cancel,
                )
                .await;
            if auto_commit && result.is_ok() && commits_after(&text) {
                result = match session
                    .execute("COMMIT", None, 0, timeout, &options.cancel)
                    .await
                {
                    Ok(_) => result,
                    Err(error) => Err(error),
                };
            }
            drop(session);
            let end = match result {
                Ok(envelope) => {
                    if auto_commit && commits_after(&text) {
                        transaction.store(TXN_IDLE, Ordering::SeqCst);
                    } else {
                        note_transaction(&transaction, &text, true);
                    }
                    match send_envelope(envelope, options.row_limit.get(), sink.as_mut()).await {
                        Ok(()) => RunEnd::Completed,
                        Err(DriverError::Cancelled) => RunEnd::Cancelled,
                        Err(error) => RunEnd::Failed(error),
                    }
                }
                Err(DriverError::Cancelled) => RunEnd::Cancelled,
                Err(DriverError::Timeout { server_cancelled, .. }) => RunEnd::TimedOut { server_cancelled },
                Err(error) => {
                    if matches!(error, DriverError::ConnectionLost { .. }) {
                        status.lose();
                        transaction.store(TXN_UNKNOWN, Ordering::SeqCst);
                    } else {
                        note_transaction(&transaction, &text, false);
                    }
                    RunEnd::Failed(error)
                }
            };
            status.finish();
            Ok(RunSummary {
                elapsed: started.elapsed(),
                end,
                transaction_state: match transaction.load(Ordering::SeqCst) {
                    TXN_OPEN => TransactionState::InTransaction,
                    TXN_UNKNOWN => TransactionState::Unknown,
                    _ => TransactionState::Idle,
                },
            })
        });
        let outcome = running.await.unwrap_or_else(|_| {
            self.status.lose();
            Err(DriverError::ConnectionLost {
                during: LossPhase::Statement,
            })
        });
        drop(guard.disarm());
        outcome
    }

    async fn transaction_state(&self, options: CallOptions) -> Result<TransactionState, DriverError> {
        // Ask the server where the login may read V$TRANSACTION; where
        // it may not, the tracked state is the answer.
        let sql = "SELECT COUNT(*) FROM V$SESSION s JOIN V$TRANSACTION t ON t.ADDR = s.TADDR \
                   WHERE s.SID = TO_NUMBER(SYS_CONTEXT('USERENV', 'SID'))";
        let mut client = self.client.lock().await;
        let timeout = crate::connection::call_timeout(&options);
        match client.execute(sql, None, 1, timeout, options.cancel()).await {
            Ok(envelope) => {
                let rows = decode_rows(envelope.rows, &envelope.column_type_names);
                let open = rows.first().and_then(|row| crate::catalog::i64_at(row, 0)).unwrap_or(0) > 0;
                self.transaction
                    .store(if open { TXN_OPEN } else { TXN_IDLE }, Ordering::SeqCst);
                Ok(if open {
                    TransactionState::InTransaction
                } else {
                    TransactionState::Idle
                })
            }
            Err(DriverError::Cancelled) => Err(DriverError::Cancelled),
            Err(_) => Ok(self.tracked_state()),
        }
    }

    async fn explain_plan(
        &self,
        variant: &ExplainVariant,
        statement: UserSql,
        options: RunOptions,
        sink: Box<dyn ResultSink>,
    ) -> Result<RunSummary, DriverError> {
        match variant.step {
            ExplainStep::SqlPrefix => {
                let sql = UserSql::new(format!("{} {}", variant.sql_prefix, statement.as_str()));
                self.run(sql, options, sink).await
            }
            ExplainStep::Driver { .. } => {
                self.status.begin()?;
                let guard = options.cancel.clone().drop_guard();
                let client = self.client.clone();
                let status = self.status.clone();
                let transaction = self.transaction.clone();
                let timeout = effective_timeout(self.statement_timeout, options.deadline);
                let running = tokio::spawn(async move {
                    let started = Instant::now();
                    let mut sink = sink;
                    let result = client
                        .lock()
                        .await
                        .explain(statement.as_str(), timeout, &options.cancel)
                        .await;
                    let end = match result {
                        Ok(envelope) => match send_envelope(envelope, options.row_limit.get(), sink.as_mut()).await {
                            Ok(()) => RunEnd::Completed,
                            Err(DriverError::Cancelled) => RunEnd::Cancelled,
                            Err(error) => RunEnd::Failed(error),
                        },
                        Err(DriverError::Cancelled) => RunEnd::Cancelled,
                        Err(DriverError::Timeout { server_cancelled, .. }) => RunEnd::TimedOut { server_cancelled },
                        Err(error) => {
                            if matches!(error, DriverError::ConnectionLost { .. }) {
                                status.lose();
                            }
                            RunEnd::Failed(error)
                        }
                    };
                    status.finish();
                    Ok(RunSummary {
                        elapsed: started.elapsed(),
                        end,
                        transaction_state: match transaction.load(Ordering::SeqCst) {
                            TXN_OPEN => TransactionState::InTransaction,
                            TXN_UNKNOWN => TransactionState::Unknown,
                            _ => TransactionState::Idle,
                        },
                    })
                });
                let outcome = running.await.unwrap_or_else(|_| {
                    self.status.lose();
                    Err(DriverError::ConnectionLost {
                        during: LossPhase::Statement,
                    })
                });
                drop(guard.disarm());
                outcome
            }
        }
    }

    fn database(&self) -> Option<String> {
        self.current_schema.try_lock().ok().map(|schema| schema.clone())
    }

    /// The schema unqualified names resolve to, which is what the
    /// sidebar calls the session's database on Oracle.
    async fn use_database(&self, database: &str, options: CallOptions) -> Result<(), DriverError> {
        let sql = format!("ALTER SESSION SET CURRENT_SCHEMA = {}", quote(database));
        let mut client = self.client.lock().await;
        client
            .execute(
                &sql,
                None,
                0,
                crate::connection::call_timeout(&options),
                options.cancel(),
            )
            .await?;
        *self.current_schema.lock().await = database.to_owned();
        Ok(())
    }

    async fn close(&self) {
        self.client.lock().await.close().await;
        self.status.lose();
    }
}

fn effective_timeout(session: Option<Duration>, run: Option<Duration>) -> Option<Duration> {
    match (session, run) {
        (Some(session), Some(run)) => Some(session.min(run)),
        (Some(session), None) => Some(session),
        (None, run) => run,
    }
}

/// Send one envelope as a result set or a command completion, keeping
/// at most `limit` rows and saying so where there were more.
async fn send_envelope(envelope: Envelope, limit: u64, sink: &mut dyn ResultSink) -> Result<(), DriverError> {
    if !envelope.has_result_set {
        send_notices(sink, &envelope.dbms_output, &envelope.warnings).await?;
        let flow = sink
            .accept(ResultEvent::CommandCompleted {
                rows_affected: u64::try_from(envelope.rows_affected).ok(),
            })
            .await;
        return if flow == tablepro_core::SinkFlow::ConsumerGone {
            Err(DriverError::Cancelled)
        } else {
            Ok(())
        };
    }
    let type_names = envelope.column_type_names.clone();
    let rows = decode_rows(envelope.rows, &type_names);
    let truncated = envelope.is_truncated || rows.len() as u64 > limit;
    let mut emitter = ReadEmitter::new(sink);
    emitter.start(result_columns(envelope.columns, &type_names)).await?;
    for row in rows.into_iter().take(limit as usize) {
        emitter.row(row).await?;
    }
    if truncated {
        emitter.send(ResultEvent::RowLimitReached { retained: limit }).await?;
    }
    emitter.finish_with(truncated).await?;
    for (severity, lines) in [("DBMS_OUTPUT", &envelope.dbms_output), ("WARNING", &envelope.warnings)] {
        for line in lines.iter().take(100) {
            emitter
                .send(ResultEvent::Notice(tablepro_core::ServerNotice {
                    severity: severity.to_owned(),
                    message: line.clone(),
                    code: None,
                }))
                .await?;
        }
    }
    Ok(())
}

/// Track what the session holds from the statement that just ran.
/// Oracle opens a transaction at the first DML, commits around DDL,
/// and rolls back only the failed statement, so a failure inside a
/// transaction leaves it open.
fn note_transaction(transaction: &AtomicU8, sql: &str, succeeded: bool) {
    let verb = first_verb(sql);
    match verb.as_str() {
        "COMMIT" | "ROLLBACK" => transaction.store(TXN_IDLE, Ordering::SeqCst),
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" => {
            if succeeded {
                transaction.store(TXN_OPEN, Ordering::SeqCst);
            }
        }
        // DDL commits before and after itself, even where it fails.
        "CREATE" | "ALTER" | "DROP" | "TRUNCATE" | "GRANT" | "REVOKE" | "RENAME" | "COMMENT" | "ANALYZE" | "AUDIT"
        | "NOAUDIT" | "FLASHBACK" | "PURGE" => {
            transaction.store(TXN_IDLE, Ordering::SeqCst);
        }
        // A PL/SQL block may commit or roll back inside itself.
        "BEGIN" | "DECLARE" | "CALL" | "EXEC" | "EXECUTE" => {
            if succeeded {
                transaction.store(TXN_UNKNOWN, Ordering::SeqCst);
            }
        }
        _ => {}
    }
}

/// Whether auto transaction control commits after this statement: a
/// write, or a PL/SQL block that may have written. DDL commits around
/// itself and a read opens no transaction, so neither needs one.
fn commits_after(sql: &str) -> bool {
    matches!(
        first_verb(sql).as_str(),
        "INSERT" | "UPDATE" | "DELETE" | "MERGE" | "BEGIN" | "DECLARE" | "CALL" | "EXEC" | "EXECUTE"
    )
}

fn first_verb(sql: &str) -> String {
    let mut text = sql.trim_start();
    loop {
        if let Some(rest) = text.strip_prefix("--") {
            text = rest.lines().nth(1).unwrap_or("").trim_start();
        } else if let Some(rest) = text.strip_prefix("/*") {
            match rest.find("*/") {
                Some(end) => text = rest[end + 2..].trim_start(),
                None => return String::new(),
            }
        } else {
            break;
        }
    }
    text.chars()
        .take_while(|character| character.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase()
}

/// Oracle has no read-only session, so the editor itself refuses
/// anything but a plain read when the connection is read-only. A
/// SELECT ... FOR UPDATE takes locks and is refused too.
fn reads_only(sql: &str) -> bool {
    if statement_access(sql, GRAMMAR) != StatementAccess::Read {
        return false;
    }
    let upper = sql.to_ascii_uppercase();
    !upper.contains("FOR UPDATE") && !upper.contains("FOR SHARE")
}

/// One trailing terminator off a plain statement, which Oracle's
/// parser refuses. A PL/SQL block keeps its semicolons; the helper
/// runs it whole.
pub(crate) fn strip_terminator(sql: &str) -> String {
    let text = sql.trim();
    let verb = first_verb(text);
    let plain = matches!(
        verb.as_str(),
        "SELECT"
            | "WITH"
            | "INSERT"
            | "UPDATE"
            | "DELETE"
            | "MERGE"
            | "COMMIT"
            | "ROLLBACK"
            | "ALTER"
            | "DROP"
            | "TRUNCATE"
            | "GRANT"
            | "REVOKE"
            | "SET"
            | "EXPLAIN"
            | "RENAME"
            | "COMMENT"
    );
    match plain.then(|| text.strip_suffix(';')).flatten() {
        Some(stripped) => stripped.trim_end().to_owned(),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_reads_pass_the_guard() {
        for read in [
            "SELECT 1 FROM DUAL",
            "WITH c AS (SELECT 1 AS a FROM DUAL) SELECT a FROM c",
        ] {
            assert!(reads_only(read), "{read}");
        }
        for write in [
            "DELETE FROM t",
            "DROP TABLE t",
            "UPDATE t SET a = 1",
            "SELECT * FROM t FOR UPDATE",
            "BEGIN DELETE FROM t; END;",
            "CALL proc()",
        ] {
            assert!(!reads_only(write), "{write}");
        }
    }

    #[test]
    fn terminators_come_off_plain_statements_only() {
        assert_eq!(strip_terminator("SELECT 1 FROM DUAL;"), "SELECT 1 FROM DUAL");
        assert_eq!(strip_terminator("  COMMIT;  "), "COMMIT");
        assert_eq!(
            strip_terminator("BEGIN DELETE FROM t; COMMIT; END;"),
            "BEGIN DELETE FROM t; COMMIT; END;"
        );
        assert_eq!(
            strip_terminator("CREATE OR REPLACE PROCEDURE p AS BEGIN NULL; END;"),
            "CREATE OR REPLACE PROCEDURE p AS BEGIN NULL; END;"
        );
    }

    #[test]
    fn transaction_tracking_follows_oracle_rules() {
        let state = AtomicU8::new(TXN_IDLE);
        note_transaction(&state, "INSERT INTO t VALUES (1)", true);
        assert_eq!(state.load(Ordering::SeqCst), TXN_OPEN);
        note_transaction(&state, "INSERT INTO t VALUES (2)", false);
        assert_eq!(
            state.load(Ordering::SeqCst),
            TXN_OPEN,
            "a failed statement keeps the transaction"
        );
        note_transaction(&state, "CREATE TABLE x (a NUMBER)", true);
        assert_eq!(state.load(Ordering::SeqCst), TXN_IDLE, "DDL commits around itself");
        note_transaction(&state, "-- note\nUPDATE t SET a = 1", true);
        assert_eq!(state.load(Ordering::SeqCst), TXN_OPEN);
        note_transaction(&state, "ROLLBACK", true);
        assert_eq!(state.load(Ordering::SeqCst), TXN_IDLE);
    }

    #[test]
    fn auto_control_commits_after_writes_only() {
        for write in [
            "INSERT INTO t VALUES (1)",
            "-- note\nupdate t set a = 1",
            "BEGIN DELETE FROM t; END;",
            "CALL proc()",
        ] {
            assert!(commits_after(write), "{write}");
        }
        for other in [
            "SELECT 1 FROM DUAL",
            "CREATE TABLE x (a NUMBER)",
            "COMMIT",
            "EXPLAIN PLAN FOR SELECT 1 FROM DUAL",
        ] {
            assert!(!commits_after(other), "{other}");
        }
    }
}
