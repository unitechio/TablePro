package oracle

import (
	"database/sql/driver"
	"encoding/json"
	"errors"
	"strings"
	"testing"
	"time"

	goora "github.com/sijms/go-ora/v2"
	"github.com/sijms/go-ora/v2/configurations"
	"github.com/sijms/go-ora/v2/network"
)

type envelopeReply struct {
	Columns               []string            `json:"columns"`
	ColumnTypeNames       []string            `json:"columnTypeNames"`
	ColumnClassifications []*string           `json:"columnClassifications"`
	Rows                  [][]json.RawMessage `json:"rows"`
	RowsAffected          int64               `json:"rowsAffected"`
	HasResultSet          bool                `json:"hasResultSet"`
	IsTruncated           bool                `json:"isTruncated"`
	TruncatedLobCount     int                 `json:"truncatedLobCount"`
	SessionLost           bool                `json:"sessionLost"`
	DBMSOutput            []string            `json:"dbmsOutput"`
	Warnings              []string            `json:"warnings"`
	Done                  bool                `json:"done"`
}

func decodeEnvelope(t *testing.T, encoded []byte, failure *bridgeError) envelopeReply {
	t.Helper()
	if failure != nil {
		t.Fatalf("the helper answered with a failure: %v", failure)
	}
	var reply envelopeReply
	if err := json.Unmarshal(encoded, &reply); err != nil {
		t.Fatalf("the reply is not JSON: %v\n%s", err, encoded)
	}
	return reply
}

func mustExecute(t *testing.T, entry *session, operationID uint64, request executeRequest) envelopeReply {
	t.Helper()
	encoded, failure := entry.execute(operationID, request)
	return decodeEnvelope(t, encoded, failure)
}

func TestExecuteFormatsOracleTypesWithoutLosingPrecision(t *testing.T) {
	when := time.Date(2026, 12, 18, 10, 30, 15, 123456789, time.UTC)
	tz := time.Date(2026, 12, 18, 10, 30, 15, 0, time.FixedZone("", 7*3600))
	server := newFakeServer(tableOf(
		[]fakeColumn{
			{"AMOUNT", "NUMBER"}, {"NAME", "NCHAR"}, {"CREATED", "DATE"},
			{"STAMP", "TimeStampDTY"}, {"STAMP_TZ", "TimeStampTZ_DTY"},
			{"DATA", "RAW"}, {"NOTE", "OCIClobLocator"}, {"PIC", "OCIBlobLocator"},
			{"RATIO", "IBDouble"}, {"FLAG", "Boolean"}, {"SPAN", "IntervalDS_DTY"},
			{"RID", "ROWID"}, {"EMPTY", "NCHAR"},
		},
		[][]any{{
			"12345678901234567890.123456789", "héllo", when, when, tz,
			[]byte{0xde, 0xad}, "long text", []byte{1, 2, 3},
			1.5, true, "+01 02:03:04.000000", "AAAR3sAAEAAAACXAAA", nil,
		}},
	))
	entry := connectedSession(t, server)
	reply := mustExecute(t, entry, 2, executeRequest{SQL: "SELECT * FROM T"})

	wantTypes := []string{"NUMBER", "VARCHAR2", "DATE", "TIMESTAMP", "TIMESTAMP WITH TIME ZONE",
		"RAW", "CLOB", "BLOB", "BINARY_DOUBLE", "BOOLEAN", "INTERVAL DAY TO SECOND", "ROWID", "VARCHAR2"}
	if strings.Join(reply.ColumnTypeNames, ",") != strings.Join(wantTypes, ",") {
		t.Fatalf("column types are %v, want %v", reply.ColumnTypeNames, wantTypes)
	}
	if !reply.HasResultSet || len(reply.Rows) != 1 {
		t.Fatalf("reply hasResultSet %v rows %d", reply.HasResultSet, len(reply.Rows))
	}
	row := make([]string, len(reply.Rows[0]))
	for i, raw := range reply.Rows[0] {
		row[i] = string(raw)
	}
	want := []string{
		`"12345678901234567890.123456789"`, `"héllo"`, `"2026-12-18 10:30:15"`,
		`"2026-12-18 10:30:15.123456789"`, `"2026-12-18 10:30:15 +07:00"`,
		`{"bytes":"3q0="}`, `"long text"`, `{"bytes":"AQID"}`,
		`"1.5"`, `"TRUE"`, `"+01 02:03:04.000000"`, `"AAAR3sAAEAAAACXAAA"`, `null`,
	}
	if strings.Join(row, "|") != strings.Join(want, "|") {
		t.Fatalf("row is %v\nwant %v", row, want)
	}
	if reply.DBMSOutput == nil || reply.Warnings == nil {
		t.Fatal("dbmsOutput and warnings must always be present as arrays")
	}
}

func TestExecuteRowCapTruncates(t *testing.T) {
	server := newFakeServer(tableOf(
		[]fakeColumn{{"ID", "NUMBER"}},
		[][]any{{"1"}, {"2"}, {"3"}},
	))
	entry := connectedSession(t, server)
	reply := mustExecute(t, entry, 2, executeRequest{SQL: "SELECT ID FROM T", RowCap: 2})
	if len(reply.Rows) != 2 || !reply.IsTruncated {
		t.Fatalf("rows %d truncated %v, want 2 and true", len(reply.Rows), reply.IsTruncated)
	}
}

func TestExecuteDMLAndPLSQLCaptureDBMSOutput(t *testing.T) {
	entry := connectedSession(t, newFakeServer(tableOf(nil, nil)))
	reply := mustExecute(t, entry, 2, executeRequest{SQL: "BEGIN DBMS_OUTPUT.PUT_LINE('x'); END;"})
	if reply.HasResultSet {
		t.Fatal("a PL/SQL block must not report a result set")
	}
	if len(reply.DBMSOutput) != 1 || reply.DBMSOutput[0] != "hello from plsql" {
		t.Fatalf("dbmsOutput is %v", reply.DBMSOutput)
	}
	reply = mustExecute(t, entry, 3, executeRequest{SQL: "UPDATE T SET A = 1"})
	if reply.RowsAffected != 1 {
		t.Fatalf("rowsAffected is %d, want 1", reply.RowsAffected)
	}
}

func TestExecuteServerErrorCarriesORACode(t *testing.T) {
	server := newFakeServer(tableOf(nil, nil))
	server.execErr = &network.OracleError{ErrCode: 942, ErrMsg: "ORA-00942: table or view does not exist"}
	entry := connectedSession(t, server)
	_, failure := entry.execute(2, executeRequest{SQL: "DROP TABLE NOPE"})
	if failure == nil || failure.Kind != kindServer || failure.Code != 942 {
		t.Fatalf("failure is %+v, want server ORA-00942", failure)
	}
	if !strings.Contains(failure.Message, "ORA-00942") {
		t.Fatalf("message is %q", failure.Message)
	}
}

func TestCursorStreamsInBatches(t *testing.T) {
	rows := make([][]any, 10)
	for i := range rows {
		rows[i] = []any{string(rune('0' + i))}
	}
	server := newFakeServer(tableOf([]fakeColumn{{"ID", "NUMBER"}}, rows))
	entry := connectedSession(t, server)

	encoded, failure := entry.openCursor(2, cursorRequest{
		executeRequest: executeRequest{SQL: "SELECT ID FROM T"}, BatchRows: 3,
	})
	reply := decodeEnvelope(t, encoded, failure)
	sizes := []int{len(reply.Rows)}
	for !reply.Done {
		encoded, failure = entry.fetch(2)
		reply = decodeEnvelope(t, encoded, failure)
		sizes = append(sizes, len(reply.Rows))
	}
	if strings.Join(intsToStrings(sizes), ",") != "3,3,3,1" {
		t.Fatalf("batch sizes are %v, want [3 3 3 1]", sizes)
	}
	if _, failure := entry.fetch(2); failure == nil {
		t.Fatal("fetch after done must fail")
	}
}

func intsToStrings(values []int) []string {
	out := make([]string, len(values))
	for i, value := range values {
		out[i] = string(rune('0' + value))
	}
	return out
}

func TestExplainUsesDBMSXPlanAndCleansUp(t *testing.T) {
	server := newFakeServer(tableOf(nil, nil))
	entry := connectedSession(t, server)
	encoded, failure := entry.explain(2, explainRequest{SQL: "SELECT * FROM T;"})
	reply := decodeEnvelope(t, encoded, failure)
	if len(reply.Rows) != 2 || string(reply.Rows[0][0]) != `"Plan hash value: 123"` {
		t.Fatalf("plan rows are %v", reply.Rows)
	}
	execs := strings.Join(server.executed(), "\n")
	if !strings.Contains(execs, "EXPLAIN PLAN SET STATEMENT_ID") ||
		!strings.Contains(execs, "DELETE FROM PLAN_TABLE") {
		t.Fatalf("execs are %q", execs)
	}
	if strings.Contains(execs, "FROM T; FOR") || strings.Contains(execs, "FOR SELECT * FROM T;") {
		t.Fatalf("the terminator was not trimmed: %q", execs)
	}
}

func TestPingSelectsFromDual(t *testing.T) {
	entry := connectedSession(t, newFakeServer(tableOf(nil, nil)))
	if failure := entry.ping(2); failure != nil {
		t.Fatalf("ping failed: %v", failure)
	}
}

func TestBindParametersConvertByShape(t *testing.T) {
	values := []cell{
		textCell("42"), textCell("3.1400"), textCell("007"), textCell("hello"),
		textCell("2026-12-18 10:30:15"), textCell("TRUE"), nullCell(),
		bytesCell([]byte{9}),
	}
	arguments, failure := bindParameters(values)
	if failure != nil {
		t.Fatalf("binding failed: %v", failure)
	}
	if _, ok := arguments[0].(*goora.Number); !ok {
		t.Fatalf("42 bound as %T, want *goora.Number", arguments[0])
	}
	if number, ok := arguments[1].(*goora.Number); !ok {
		t.Fatalf("3.1400 bound as %T", arguments[1])
	} else if text, err := number.String(); err != nil || text != "3.14" {
		t.Fatalf("3.1400 became %q (%v)", text, err)
	}
	if arguments[2] != "007" {
		t.Fatalf("007 bound as %#v, want text", arguments[2])
	}
	if arguments[3] != "hello" {
		t.Fatalf("hello bound as %#v", arguments[3])
	}
	if _, ok := arguments[4].(time.Time); !ok {
		t.Fatalf("timestamp bound as %T", arguments[4])
	}
	if flag, ok := arguments[5].(goora.PLBool); !ok || !bool(flag) {
		t.Fatalf("TRUE bound as %#v", arguments[5])
	}
	if arguments[6] != nil {
		t.Fatalf("null bound as %#v", arguments[6])
	}
}

func TestConfigValidationAndURL(t *testing.T) {
	base := connectionConfig{
		Host: "db.example", Port: 1521, Username: "sys", Password: "p@ss/word",
		ServiceName: "orclpdb", Role: roleNormal, TLSMode: tlsModeDisabled,
	}
	if failure := base.validate(); failure != nil {
		t.Fatalf("valid config refused: %v", failure)
	}
	url := base.connectionURL()
	parsed, err := configurations.ParseConfig(url)
	if err != nil {
		t.Fatalf("go-ora cannot parse the DSN: %v", err)
	}
	if parsed.DBAPrivilege != configurations.NONE {
		t.Fatalf("normal role must override the SYS default, privilege is %v", parsed.DBAPrivilege)
	}
	if parsed.Password != base.Password || parsed.ServiceName != "orclpdb" {
		t.Fatalf("DSN round trip lost data: service %q", parsed.ServiceName)
	}

	sid := base
	sid.ServiceName = ""
	sid.SID = "ORCL"
	sid.Role = roleSysDBA
	parsed, err = configurations.ParseConfig(sid.connectionURL())
	if err != nil {
		t.Fatalf("go-ora cannot parse the SID DSN: %v", err)
	}
	if parsed.SID != "ORCL" || parsed.DBAPrivilege != configurations.SYSDBA {
		t.Fatalf("SID/sysdba parsed as sid %q privilege %v", parsed.SID, parsed.DBAPrivilege)
	}

	both := base
	both.SID = "ORCL"
	if failure := both.validate(); failure == nil || failure.Kind != kindConfiguration {
		t.Fatalf("service+sid accepted: %+v", failure)
	}
	badRole := base
	badRole.Role = "sysasm"
	if failure := badRole.validate(); failure == nil {
		t.Fatal("unknown role accepted")
	}
}

func TestErrorClassification(t *testing.T) {
	cancelled := resolveFailure(sessionConnected, stopCancelled,
		&network.OracleError{ErrCode: 1013, ErrMsg: "ORA-01013: user requested cancel of current operation"})
	if cancelled.Kind != kindCancelled {
		t.Fatalf("ORA-01013 classified as %+v", cancelled)
	}
	lost := classifyError(errors.New("ORA-03113: end-of-file on communication channel"))
	if lost.Kind != kindServer || lost.Code != 3113 {
		t.Fatalf("ORA-03113 classified as %+v", lost)
	}
	if !isConnectionFailure(errors.New("ORA-03113: end-of-file")) {
		t.Fatal("ORA-03113 must count as a connection failure")
	}
	plain := classifyError(errors.New("boom"))
	if plain.Kind != kindInternal {
		t.Fatalf("plain error classified as %+v", plain)
	}
}

func TestRouting(t *testing.T) {
	for statement, wantExec := range map[string]bool{
		"SELECT 1 FROM DUAL":                             false,
		"-- note\nSELECT 1 FROM DUAL":                    false,
		"WITH x AS (SELECT 1 FROM DUAL) SELECT * FROM x": false,
		"INSERT INTO T VALUES (1)":                       true,
		"/* c */ UPDATE T SET A = 1":                     true,
		"CREATE TABLE T (A NUMBER)":                      true,
		"BEGIN NULL; END;":                               true,
		"DECLARE x NUMBER; BEGIN NULL; END;":             true,
		"COMMIT":                                         true,
	} {
		if got := routesToExec(statement); got != wantExec {
			t.Errorf("routesToExec(%q) = %v, want %v", statement, got, wantExec)
		}
	}
	if !isPLSQLBlock("BEGIN NULL; END;") || isPLSQLBlock("SELECT 1 FROM DUAL") {
		t.Fatal("PL/SQL detection is wrong")
	}
}

func TestNormalizeTypeName(t *testing.T) {
	for wire, want := range map[string]string{
		"NCHAR": "VARCHAR2", "CHAR": "CHAR", "OCIClobLocator": "CLOB",
		"OCIBlobLocator": "BLOB", "TimeStampDTY": "TIMESTAMP",
		"TimeStampTZ_DTY": "TIMESTAMP WITH TIME ZONE",
		"IntervalYM_DTY":  "INTERVAL YEAR TO MONTH",
		"IBFloat":         "BINARY_FLOAT", "NUMBER": "NUMBER", "ROWID": "ROWID",
	} {
		if got := normalizeTypeName(wire); got != want {
			t.Errorf("normalizeTypeName(%q) = %q, want %q", wire, got, want)
		}
	}
}

func TestCancelStopsRunningStatement(t *testing.T) {
	server := newFakeServer(tableOf(nil, nil))
	entry := connectedSession(t, server)
	server.blockQuery = true
	done := make(chan *bridgeError, 1)
	go func() {
		_, failure := entry.execute(2, executeRequest{SQL: "SELECT * FROM T"})
		done <- failure
	}()
	// Give the statement time to reach the blocking query.
	time.Sleep(100 * time.Millisecond)
	entry.cancel(2)
	select {
	case failure := <-done:
		if failure == nil || failure.Kind != kindCancelled {
			t.Fatalf("cancelled statement answered %+v", failure)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("cancel did not stop the statement")
	}
}

func TestTimeoutStopsRunningStatement(t *testing.T) {
	server := newFakeServer(tableOf(nil, nil))
	entry := connectedSession(t, server)
	server.blockQuery = true
	_, failure := entry.execute(2, executeRequest{SQL: "SELECT * FROM T", TimeoutSeconds: 0.1})
	if failure == nil || failure.Kind != kindTimeout {
		t.Fatalf("timed out statement answered %+v", failure)
	}
}

func TestConnectReportsIdentity(t *testing.T) {
	server := newFakeServer(tableOf(nil, nil))
	config := connectionConfig{
		Host: "db.example", Port: 1521, Username: "hr", Password: "secret",
		ServiceName: "orclpdb", Schema: "SALES", TLSMode: tlsModeDisabled,
	}
	entry, failure := newSessionWithFactory(config, func(connectionConfig) (driver.Connector, *trackingDialer, *bridgeError) {
		return server, newTrackingDialer(), nil
	})
	if failure != nil {
		t.Fatalf("open failed: %v", failure)
	}
	defer entry.close()
	encoded, failure := entry.connect(1)
	if failure != nil {
		t.Fatalf("connect failed: %v", failure)
	}
	var identity connectResult
	if err := json.Unmarshal(encoded, &identity); err != nil {
		t.Fatalf("identity is not JSON: %v", err)
	}
	if identity.CurrentSchema != "HR" || identity.ConnectionID != 42 || identity.ServerVersion != "19.0.0.0.0" {
		t.Fatalf("identity is %+v", identity)
	}
	if execs := strings.Join(server.executed(), "\n"); !strings.Contains(execs, `ALTER SESSION SET CURRENT_SCHEMA = "SALES"`) {
		t.Fatalf("schema was not applied, execs %q", execs)
	}
}

func TestTLSModesBuildExpectedConfig(t *testing.T) {
	base := connectionConfig{Host: "db.example", Port: 2484, Username: "hr", ServiceName: "s"}
	base.TLSMode = tlsModeDisabled
	if config, failure := buildTLSConfig(base, base.hostName()); config != nil || failure != nil {
		t.Fatalf("disabled TLS built %+v (%v)", config, failure)
	}
	base.TLSMode = tlsModeRequired
	config, failure := buildTLSConfig(base, base.hostName())
	if failure != nil || config == nil || !config.InsecureSkipVerify {
		t.Fatalf("required TLS built %+v (%v)", config, failure)
	}
	// Through an SSH relay the dialled host is loopback; the name TLS
	// sends stays the server's own.
	relayed := base
	relayed.Host = "127.0.0.1"
	relayed.TLSServerName = "db.example"
	config, failure = buildTLSConfig(relayed, relayed.hostName())
	if failure != nil || config == nil || config.ServerName != "db.example" {
		t.Fatalf("relayed TLS built %+v (%v)", config, failure)
	}
	base.TLSMode = tlsModeVerifyIdentity
	base.CACertificatePath = "/nonexistent/ca.pem"
	if _, failure := buildTLSConfig(base, base.hostName()); failure == nil || failure.Kind != kindConfiguration {
		t.Fatalf("missing CA answered %+v", failure)
	}
}

func TestLobCellTruncatesAndCounts(t *testing.T) {
	lob := newLobCell(4, nil)
	if err := lob.Scan("123456"); err != nil {
		t.Fatalf("scan failed: %v", err)
	}
	if !lob.truncated {
		t.Fatal("oversized LOB was not marked truncated")
	}
	cell := lob.cell(columnInfo{databaseTypeName: "CLOB"})
	if cell.text != "1234" {
		t.Fatalf("truncated LOB text is %q", cell.text)
	}
}
