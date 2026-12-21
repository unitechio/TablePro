# Oracle

Driver id `oracle`, crate `core/crates/drivers/oracle`. The contract it implements is in [adding-drivers.md](../adding-drivers.md).

The driver speaks Oracle's wire protocol in process through Oracle's own thin client, the `oracledb` crate, pinned to an exact beta (26.0.0-beta.6). It needs no Oracle Instant Client. The Windows app registers the driver through the FFI crate's `engines` feature. The Linux app does not register it yet.

The beta is a deliberate trade. It speaks to Oracle Database 12 and later, so 10.2 and 11g servers no longer connect, and its API may still change between betas, which is why the version is pinned exactly. It covers SID and service name logins, SYSDBA and SYSOPER roles, tnsnames.ora aliases, DBMS_OUTPUT, LOBs and TCPS. Statement cancellation is bounded by the statement timeout, since the client has no break call another thread can make; a cancelled statement with no timeout gives the session up as lost. The OCI and OCI8 driver choices need Oracle Instant Client on the machine and are refused by name until a backend for them lands.

## Connections

- The default port is 1521.
- The connection form's database field is a service name, such as `ORCLPDB1`. A SID goes in the same field behind a `sid:` prefix, as in `sid:XE`. The two are never both sent. The extended form writes an `ora:v1:` spec in the same field instead: service, SID, a TNS alias resolved through tnsnames.ora (`TNS_ADMIN` names its folder), a long descriptor, or a JDBC-style URL, with the thin, OCI or OCI8 driver choice, read-only, a session time zone, a startup script and a keep-alive interval beside it. An empty host in a URL is this machine, as in `oracle:thin:@:15211:portal1`. A connect error names the effective host, port and SID or service that was dialled.
- A username ending in `as sysdba` or `as sysoper`, as in `sys as sysdba`, logs in with that role. Any other username is a normal login.
- A connection URL is `oracle://user:password@host:1521/SERVICE`. The path is the service name. `?sid=XE` names a SID instead, and `?service_name=PROD` a service where the path is empty. An Oracle JDBC thin URL is read too: `jdbc:oracle:thin:@host:1521:XE` names the SID, `jdbc:oracle:thin:@//host:1521/SERVICE` and `jdbc:oracle:thin:@host:1521/SERVICE` the service, each with an optional `user/password@` before the `@`. The OCI and OCI8 JDBC types, a TNS descriptor and a TNS alias are not read.
- An SSH tunnel works: the client dials a loopback relay the driver holds for the connection's life, and each session, the workspace session, an editor tab or a streamed read, opens its own stream through the tunnel. Only this user's processes are carried by the relay. Where a loopback connection's owner cannot be named, as on macOS, the relay carries no one and the login fails. A TNS alias cannot go through a tunnel, since it resolves to the real host; the long format can.
- Schemas are users. The sidebar lists tables, views, materialized views, database links, sequences, functions, procedures, packages, types, synonyms and triggers. A package row opens into its body, the routines it declares and the types it declares; a type row opens into its body. Each opens its definition, read through `DBMS_METADATA.GET_DDL` where the login may, and each drops by name from the sidebar menu. A public database link lists beside every schema; public synonyms list only in an all-schemas read, as a fresh database holds over a thousand of them for the dictionary alone.

## TLS

Plain Oracle Net on port 1521 is not encrypted, so a new connection starts with TLS off. TCPS is a separate listener, usually on port 2484. A TLS mode on that port wraps the connection in TLS and checks the certificate against the host and the public roots. There is no mode that tries TLS and falls back, because the listener is one or the other. The CA path is read as an Oracle wallet folder holding `ewallet.pem`; a CA file on its own, a client certificate and a server name override are refused by name until the thin client accepts them.

## SQL and PL/SQL

The editor's grammar is `SqlGrammar::Oracle`. A PL/SQL block or unit is one statement: `DECLARE` and `BEGIN ... END`, and a created procedure, function, package, package body, type body or trigger, hold their own semicolons. Binds are `:1`, `:2` and so on. Identifiers fold to upper case unquoted and keep their case in double quotes.

Two spellings are not read yet. A `q'[...]'` string is lexed as ordinary text, so a semicolon inside one splits the statement. A SQL*Plus `/` on its own line is not a terminator, so a script that ends a PL/SQL unit with `/` sends the slash as a statement of its own. Remove it before running the script.

`EXPLAIN PLAN FOR` writes to the plan table, as Oracle does. A statement the server refuses reports its `ORA-` number, such as `ORA-00942`.

## History

A run that can hold a password stays out of the query history: `CREATE USER`, `ALTER USER`, a database link, a credential, and a role or grant that carries `IDENTIFIED BY`.

## Not covered

- A PL/SQL debugger. A package member's definition is the package specification that declares it, and overloads share one row per routine name.
- Oracle wallet sign-in beyond a wallet folder as the CA path. A long descriptor's address list is walked by the client, so RAC and SCAN failover work there; the plain host and port form names one host.
- The OCI and OCI8 drivers, which need Oracle Instant Client. They are refused by name in the connection spec until a backend for them lands.
- Auto-disconnect after idle time and the transaction control choice are stored in the spec but not applied yet. Keep-alive pings the workspace session; editor tabs are not pinged.
- Oracle Text and spatial type editors.
