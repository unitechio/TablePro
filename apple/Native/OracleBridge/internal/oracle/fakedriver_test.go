package oracle

import (
	"context"
	"database/sql"
	"database/sql/driver"
	"errors"
	"io"
	"reflect"
	"strings"
	"sync"
	"testing"

	goora "github.com/sijms/go-ora/v2"
)

type fakeColumn struct {
	name     string
	typeName string
}

type fakeTable struct {
	columns []fakeColumn
	rows    [][]any
	failAt  int
}

func tableOf(columns []fakeColumn, rows [][]any) fakeTable {
	return fakeTable{columns: columns, rows: rows, failAt: -1}
}

type fakeServer struct {
	mu          sync.Mutex
	table       fakeTable
	outputLines []string
	execs       []string
	queries     []string
	execArgs    [][]driver.NamedValue
	execErr     error
	queryErr    error
	identity    fakeTable
	planLines   []string
	blockQuery  bool
}

func newFakeServer(table fakeTable) *fakeServer {
	return &fakeServer{
		table: table,
		identity: tableOf(
			[]fakeColumn{{"CURRENT_SCHEMA", "NCHAR"}, {"SID", "NCHAR"}, {"DB_VERSION", "NCHAR"}},
			[][]any{{"HR", "42", "19.0.0.0.0"}},
		),
		planLines: []string{"Plan hash value: 123", "SELECT STATEMENT"},
	}
}

func (f *fakeServer) Connect(context.Context) (driver.Conn, error) {
	return &fakeConn{server: f}, nil
}

func (f *fakeServer) Driver() driver.Driver {
	return fakeDriver{}
}

func (f *fakeServer) executed() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]string(nil), f.execs...)
}

type fakeDriver struct{}

func (fakeDriver) Open(string) (driver.Conn, error) {
	return nil, errors.New("the fake server opens connections through its connector")
}

type fakeConn struct {
	server *fakeServer
}

func (c *fakeConn) Prepare(statement string) (driver.Stmt, error) {
	return &fakeStmt{conn: c, statement: statement}, nil
}

func (c *fakeConn) Close() error { return nil }

func (c *fakeConn) Begin() (driver.Tx, error) {
	return nil, errors.New("the fake server has no transactions")
}

func (c *fakeConn) CheckNamedValue(*driver.NamedValue) error { return nil }

func (c *fakeConn) QueryContext(ctx context.Context, statement string, _ []driver.NamedValue) (driver.Rows, error) {
	if c.server.blockQuery && !strings.Contains(statement, "SYS_CONTEXT") {
		<-ctx.Done()
		return nil, ctx.Err()
	}
	f := c.server
	f.mu.Lock()
	f.queries = append(f.queries, statement)
	queryErr := f.queryErr
	f.mu.Unlock()
	if queryErr != nil {
		return nil, queryErr
	}
	switch {
	case strings.Contains(statement, "SYS_CONTEXT"):
		return &fakeRows{table: f.identity}, nil
	case strings.Contains(statement, "DBMS_XPLAN"):
		rows := make([][]any, len(f.planLines))
		for i, line := range f.planLines {
			rows[i] = []any{line}
		}
		return &fakeRows{table: tableOf([]fakeColumn{{"PLAN_TABLE_OUTPUT", "NCHAR"}}, rows)}, nil
	case strings.Contains(statement, "FROM DUAL"):
		return &fakeRows{table: tableOf([]fakeColumn{{"1", "NUMBER"}}, [][]any{{"1"}})}, nil
	default:
		return &fakeRows{table: f.table}, nil
	}
}

func (c *fakeConn) ExecContext(_ context.Context, statement string, args []driver.NamedValue) (driver.Result, error) {
	f := c.server
	f.mu.Lock()
	f.execs = append(f.execs, statement)
	f.execArgs = append(f.execArgs, args)
	execErr := f.execErr
	f.mu.Unlock()
	switch {
	case strings.Contains(statement, "DBMS_OUTPUT.ENABLE"):
		return driver.RowsAffected(0), nil
	case strings.Contains(statement, "DBMS_OUTPUT.GET_LINE"):
		return driver.RowsAffected(0), f.serveGetLine(args)
	case strings.Contains(statement, "EXPLAIN PLAN"), strings.Contains(statement, "DELETE FROM PLAN_TABLE"),
		strings.Contains(statement, "ALTER SESSION"):
		return driver.RowsAffected(0), nil
	}
	if execErr != nil {
		return nil, execErr
	}
	// A PL/SQL block in the fake server writes one output line.
	if isPLSQLBlock(statement) {
		f.mu.Lock()
		f.outputLines = append(f.outputLines, "hello from plsql")
		f.mu.Unlock()
	}
	return driver.RowsAffected(1), nil
}

func (f *fakeServer) serveGetLine(args []driver.NamedValue) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	lineOut, ok := args[0].Value.(goora.Out)
	if !ok {
		return errors.New("GET_LINE line bind is not an Out")
	}
	statusOut, ok := args[1].Value.(goora.Out)
	if !ok {
		return errors.New("GET_LINE status bind is not an Out")
	}
	lineDest, ok := lineOut.Dest.(*sql.NullString)
	if !ok {
		return errors.New("GET_LINE line dest is not *sql.NullString")
	}
	statusDest, ok := statusOut.Dest.(*int64)
	if !ok {
		return errors.New("GET_LINE status dest is not *int64")
	}
	if len(f.outputLines) == 0 {
		*statusDest = 1
		*lineDest = sql.NullString{}
		return nil
	}
	*statusDest = 0
	*lineDest = sql.NullString{String: f.outputLines[0], Valid: true}
	f.outputLines = f.outputLines[1:]
	return nil
}

type fakeStmt struct {
	conn      *fakeConn
	statement string
}

func (s *fakeStmt) Close() error  { return nil }
func (s *fakeStmt) NumInput() int { return -1 }

func (s *fakeStmt) Exec(args []driver.Value) (driver.Result, error) {
	return s.conn.ExecContext(context.Background(), s.statement, namedValues(args))
}

func (s *fakeStmt) Query(args []driver.Value) (driver.Rows, error) {
	return s.conn.QueryContext(context.Background(), s.statement, namedValues(args))
}

func namedValues(args []driver.Value) []driver.NamedValue {
	named := make([]driver.NamedValue, len(args))
	for i, arg := range args {
		named[i] = driver.NamedValue{Ordinal: i + 1, Value: arg}
	}
	return named
}

type fakeRows struct {
	table  fakeTable
	served int
	closed bool
}

func (r *fakeRows) Columns() []string {
	names := make([]string, len(r.table.columns))
	for i, column := range r.table.columns {
		names[i] = column.name
	}
	return names
}

func (r *fakeRows) Close() error {
	r.closed = true
	return nil
}

func (r *fakeRows) Next(dest []driver.Value) error {
	if r.served == r.table.failAt {
		return errors.New("the fake server failed to read a row")
	}
	if r.served >= len(r.table.rows) {
		return io.EOF
	}
	for i, value := range r.table.rows[r.served] {
		dest[i] = value
	}
	r.served++
	return nil
}

func (r *fakeRows) ColumnTypeDatabaseTypeName(index int) string {
	return r.table.columns[index].typeName
}

func (r *fakeRows) ColumnTypeScanType(index int) reflect.Type {
	return reflect.TypeFor[any]()
}

func connectedSession(t *testing.T, server *fakeServer) *session {
	t.Helper()
	config := connectionConfig{
		Host: "db.example", Port: 1521, Username: "hr", Password: "secret",
		ServiceName: "orclpdb", Role: roleNormal, TLSMode: tlsModeDisabled,
	}
	entry, failure := newSessionWithFactory(config, func(connectionConfig) (driver.Connector, *trackingDialer, *bridgeError) {
		return server, newTrackingDialer(), nil
	})
	if failure != nil {
		t.Fatalf("opening the fake session failed: %v", failure)
	}
	if _, failure := entry.connect(1); failure != nil {
		t.Fatalf("connecting the fake session failed: %v", failure)
	}
	t.Cleanup(entry.close)
	return entry
}
