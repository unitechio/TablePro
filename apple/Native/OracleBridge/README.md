# OracleBridge

`tablepro-oracle-helper` is the Oracle helper process. It speaks protocol v2,
the same framed protocol as HanaBridge: `u32 length BE | u64 id BE | u8 code |
JSON body`, hello frame id 0 with `{"protocol":2,...}`, opcodes 1 open,
2 connect, 3 execute, 4 explain, 5 ping, 6 cancel, 7 close, 8 openCursor,
9 fetch, 10 closeCursor.

The driver is [go-ora](https://github.com/sijms/go-ora) v2, pure Go, so the
helper builds with `CGO_ENABLED=0` for Windows x64 and needs no Oracle client.

## Behavior

- One physical Oracle session per helper session (`sql.Conn`, pool size 1), so
  transactions, `CURRENT_SCHEMA` and DBMS_OUTPUT state stay consistent.
- Connect by service name or SID (mutually exclusive), role
  `normal|sysdba|sysoper`. The privilege is always sent explicitly because
  go-ora would otherwise default a SYS login to SYSDBA.
- Binds are positional `:1..:n`. Protocol cells are null, text or
  `{"bytes": base64}`. Text that is plainly a decimal, `TRUE`/`FALSE` or an
  ISO timestamp binds as NUMBER (exact decimal, no float), BOOLEAN or
  TIMESTAMP; other text binds as VARCHAR2 and Oracle converts it. Text with
  leading zeros (`007`) stays text.
- NUMBER results arrive as exact decimal text. DATE formats
  `YYYY-MM-DD HH24:MI:SS`, TIMESTAMP keeps its fraction, TIMESTAMP WITH TIME
  ZONE keeps its offset. RAW/BLOB/LONG RAW travel as base64 bytes;
  CLOB/NCLOB as text. LOB cells truncate at 64 MiB and count in
  `truncatedLobCount`.
- DBMS_OUTPUT is enabled once per session and drained after every execute
  into the envelope `dbmsOutput` array. Output written before a statement
  error is appended to the error message. Capture problems surface as
  envelope `warnings`, never masking the statement result.
- Explain runs `EXPLAIN PLAN SET STATEMENT_ID = ... FOR ...`, renders with
  `DBMS_XPLAN.DISPLAY(..., 'ALL')` as one `QUERY PLAN` column, then deletes
  the PLAN_TABLE rows. It needs a PLAN_TABLE the user can write to.
- Cancel and timeout cancel the statement context; go-ora sends a break and
  the server answers ORA-01013. If the break goes unanswered, the forced
  sever closes the tracked TCP socket after the grace period announced in
  the hello frame, and the session is lost.
- Errors carry `{kind, code, position, message, parameter, expected}` with
  `code` the numeric ORA code when the server sent one.

## TLS

`tlsMode` follows HanaBridge: `disabled|preferred|required|verifyCa|
verifyIdentity`, with `tlsServerName`, `caCertificatePath`,
`clientCertificatePath` and `clientKeyPath`. A non-disabled mode sets
go-ora's SSL (TCPS) option and hands it a `tls.Config` built from those
fields, so the listener must offer a TCPS endpoint (usually port 2484).

Limits: no Oracle wallet (`ewallet.p12`/`cwallet.sso`), no TCPS
distinguished-name matching beyond the TLS server name, and no RAC/SCAN
failover. Certificate verification happens in Go's TLS stack, not Oracle's.

## Known limits

- VARCHAR2 and NVARCHAR2 both report as `VARCHAR2`, CHAR and NCHAR as
  `CHAR`, CLOB and NCLOB as `CLOB`: go-ora does not expose the charset form
  that splits them.
- TIMESTAMP WITH LOCAL TIME ZONE reports in the database time zone without
  an offset, as the driver decodes it.
- OUT and IN OUT binds, REF CURSOR results and PL/SQL collection binds are
  not part of the protocol; a block that needs them fails at the server.
- DBMS_OUTPUT drains one `GET_LINE` per line (cap 10000 lines per execute),
  and only on execute, not on cursor fetch.
- `WITH ... INSERT/UPDATE/DELETE` routes as a query because the leading
  keyword is WITH; rewrite it without the WITH clause.
- INSERT/UPDATE/DELETE with `RETURNING ... INTO` needs OUT binds and is not
  supported; query the row back instead.
