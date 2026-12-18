# Oracle

Driver id `oracle`, crate `core/crates/drivers/oracle`. The contract it implements is in [adding-drivers.md](../adding-drivers.md).

No Rust client speaks Oracle's wire protocol without Oracle's own libraries, so the driver runs a helper process, as the SAP HANA driver does. The helper is `tablepro-oracle-helper.exe`, built from `apple/Native/OracleBridge` (Go, with the pure Go go-ora v2.9.0 client) by `windows/scripts/build-oracle.ps1` and copied beside the app. `TABLEPRO_ORACLE_HELPER` names another copy. The driver and the helper speak framed JSON over the helper's stdin and stdout. The Windows app registers the driver through the FFI crate's `engines` feature. The Linux app does not register it yet, because no Linux package carries the helper.

## Connections

- The default port is 1521.
- The connection form's database field is a service name, such as `ORCLPDB1`. A SID goes in the same field behind a `sid:` prefix, as in `sid:ORCL`. The two are never both sent.
- A username ending in `as sysdba` or `as sysoper`, as in `sys as sysdba`, logs in with that role. Any other username is a normal login.
- A connection URL is `oracle://user:password@host:1521/SERVICE`. The path is the service name. `?sid=ORCL` names a SID instead, and `?service_name=PROD` a service where the path is empty.
- Schemas are users. The sidebar lists tables, views, materialized views, sequences, functions, procedures and triggers. Packages, types, synonyms and database links have no kind in the driver contract, so they do not appear in the sidebar. SQL reaches them as usual.

## TLS

Plain Oracle Net on port 1521 is not encrypted, so a new connection starts with TLS off. TCPS is a separate listener, usually on port 2484. A TLS mode on that port wraps the connection in TLS and checks the certificate against the host, or against the server name override where one is set. There is no mode that tries TLS and falls back, because the listener is one or the other. An Oracle wallet is not read.

## SQL and PL/SQL

The editor's grammar is `SqlGrammar::Oracle`. A PL/SQL block or unit is one statement: `DECLARE` and `BEGIN ... END`, and a created procedure, function, package, package body, type body or trigger, hold their own semicolons. Binds are `:1`, `:2` and so on. Identifiers fold to upper case unquoted and keep their case in double quotes.

Two spellings are not read yet. A `q'[...]'` string is lexed as ordinary text, so a semicolon inside one splits the statement. A SQL*Plus `/` on its own line is not a terminator, so a script that ends a PL/SQL unit with `/` sends the slash as a statement of its own. Remove it before running the script.

`EXPLAIN PLAN FOR` writes to the plan table, as Oracle does. A statement the server refuses reports its `ORA-` number, such as `ORA-00942`.

## History

A run that can hold a password stays out of the query history: `CREATE USER`, `ALTER USER`, a database link, a credential, and a role or grant that carries `IDENTIFIED BY`.

## Not covered

- A PL/SQL debugger, and package, type, synonym and database link browsing in the sidebar.
- Oracle wallet sign-in, and RAC or SCAN failover beyond the one host a connection names.
- Oracle Text and spatial type editors.
