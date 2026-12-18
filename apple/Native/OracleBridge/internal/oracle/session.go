package oracle

import (
	"context"
	"crypto/tls"
	"database/sql"
	"database/sql/driver"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"sync"
	"time"

	goora "github.com/sijms/go-ora/v2"
	"github.com/sijms/go-ora/v2/configurations"
)

var errPingUnanswered = errors.New("the server did not answer the ping in time")

const ForcedSeverGrace = 30 * time.Second

const (
	pingDeadline = 20 * time.Second
	// SYS_CONTEXT works for every role, including SYSDBA on a closed
	// database where V$ views may not answer.
	identityQuery = "SELECT SYS_CONTEXT('USERENV','CURRENT_SCHEMA'), SYS_CONTEXT('USERENV','SID'), SYS_CONTEXT('USERENV','DB_VERSION') FROM DUAL"
)

type sessionState uint8

const (
	sessionOpened sessionState = iota
	sessionConnecting
	sessionConnected
	sessionLost
	sessionClosed
)

// connectorFactory is swapped by tests for a fake database/sql driver.
type connectorFactory func(config connectionConfig) (driver.Connector, *trackingDialer, *bridgeError)

func oracleConnector(config connectionConfig) (driver.Connector, *trackingDialer, *bridgeError) {
	tlsConfig, failure := buildTLSConfig(config, config.hostName())
	if failure != nil {
		return nil, nil, failure
	}
	connector := goora.NewConnector(config.connectionURL())
	dialer := newTrackingDialer()
	if withDialer, ok := connector.(interface {
		Dialer(configurations.DialerContext)
	}); ok {
		withDialer.Dialer(dialer)
	}
	if tlsConfig != nil {
		withTLS, ok := connector.(interface{ WithTLSConfig(*tls.Config) })
		if !ok {
			return nil, nil, internalError("the Oracle driver does not accept a TLS configuration")
		}
		withTLS.WithTLSConfig(tlsConfig)
	}
	return connector, dialer, nil
}

type session struct {
	config         connectionConfig
	connectTimeout time.Duration
	db             *sql.DB
	dialer         *trackingDialer
	slot           *operationSlot

	mu           sync.Mutex
	state        sessionState
	conn         *sql.Conn
	connectionID int64
	// Set only between fetches; a fetch takes it out while it reads.
	parkedCursor *cursor
	// DBMS_OUTPUT is enabled once per physical session, lazily, because
	// enabling it is itself a statement on the session.
	dbmsOutputEnabled bool
}

func newSession(config connectionConfig) (*session, *bridgeError) {
	return newSessionWithFactory(config, oracleConnector)
}

func newSessionWithFactory(config connectionConfig, factory connectorFactory) (*session, *bridgeError) {
	connector, dialer, failure := factory(config)
	if failure != nil {
		return nil, failure
	}
	db := sql.OpenDB(connector)
	// One physical connection: transactions, DBMS_OUTPUT state and the
	// current schema all belong to the Oracle session.
	db.SetMaxOpenConns(1)
	db.SetMaxIdleConns(1)
	entry := &session{
		config:         config,
		connectTimeout: config.connectTimeout(),
		db:             db,
		dialer:         dialer,
	}
	entry.slot = newOperationSlot(ForcedSeverGrace, entry.loseConnection)
	return entry, nil
}

func (s *session) currentState() sessionState {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.state
}

func (s *session) loseConnection() {
	s.mu.Lock()
	if s.state != sessionClosed {
		s.state = sessionLost
	}
	conn := s.conn
	s.mu.Unlock()
	s.dialer.sever()
	if conn != nil {
		go func() { _ = conn.Close() }()
	}
}

func (s *session) failure(op *operation, err error) *bridgeError {
	classified := resolveFailure(s.currentState(), op.currentStopReason(), err)
	if classified.Kind == kindConnectionLost || isConnectionFailure(err) {
		s.loseConnection()
	}
	return classified
}

func (s *session) connect(operationID uint64) ([]byte, *bridgeError) {
	stoppable, stop := context.WithCancel(context.Background())
	defer stop()
	op, err := s.slot.begin(operationID, func(stopReason) { stop() })
	if err != nil {
		s.abandonConnect()
		return nil, s.failure(nil, err)
	}
	defer s.slot.finish(op)
	if failure := s.enterConnecting(); failure != nil {
		return nil, failure
	}
	connectContext, expire := context.WithTimeout(stoppable, s.connectTimeout)
	defer expire()
	conn, identity, err := s.establish(connectContext)
	if err != nil {
		s.loseConnection()
		if s.currentState() == sessionClosed {
			return nil, closedError()
		}
		return nil, connectFailure(connectContext, err)
	}
	if failure := s.adopt(conn, identity.ConnectionID); failure != nil {
		return nil, failure
	}
	encoded, err := json.Marshal(identity)
	if err != nil {
		return nil, internalError(err.Error())
	}
	return encoded, nil
}

func (s *session) enterConnecting() *bridgeError {
	s.mu.Lock()
	defer s.mu.Unlock()
	switch s.state {
	case sessionOpened:
		s.state = sessionConnecting
		return nil
	case sessionClosed:
		return closedError()
	case sessionLost:
		return connectionLostError(nil)
	default:
		return internalError("the session has already connected")
	}
}

func (s *session) abandonConnect() {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.state == sessionOpened {
		s.state = sessionLost
	}
}

func (s *session) establish(connectContext context.Context) (*sql.Conn, connectResult, error) {
	conn, err := s.db.Conn(connectContext)
	if err != nil {
		return nil, connectResult{}, err
	}
	if schema := strings.TrimSpace(s.config.Schema); schema != "" {
		if _, err := conn.ExecContext(connectContext, setCurrentSchemaStatement(schema)); err != nil {
			_ = conn.Close()
			return nil, connectResult{}, err
		}
	}
	identity, err := readIdentity(connectContext, conn)
	if err != nil {
		_ = conn.Close()
		return nil, connectResult{}, err
	}
	return conn, identity, nil
}

func setCurrentSchemaStatement(schema string) string {
	return "ALTER SESSION SET CURRENT_SCHEMA = " + quoteIdentifier(schema)
}

func quoteIdentifier(identifier string) string {
	return `"` + strings.ReplaceAll(identifier, `"`, `""`) + `"`
}

func readIdentity(connectContext context.Context, conn *sql.Conn) (identity connectResult, err error) {
	rows, err := conn.QueryContext(connectContext, identityQuery)
	if err != nil {
		return connectResult{}, err
	}
	defer cleanupInto(&err, rows.Close)
	var schema, sessionID, version any
	if rows.Next() {
		if err := rows.Scan(&schema, &sessionID, &version); err != nil {
			return connectResult{}, err
		}
	}
	if err := rows.Err(); err != nil {
		return connectResult{}, err
	}
	identity.CurrentSchema = textValue(schema)
	identity.ServerVersion = textValue(version)
	identity.ConnectionID = integerValue(sessionID)
	return identity, nil
}

func textValue(value any) string {
	switch typed := value.(type) {
	case []byte:
		return decodeText(typed)
	case string:
		return decodeText([]byte(typed))
	case nil:
		return ""
	default:
		return fmt.Sprint(typed)
	}
}

func integerValue(value any) int64 {
	switch typed := value.(type) {
	case int64:
		return typed
	case float64:
		return int64(typed)
	case string:
		var parsed int64
		_, _ = fmt.Sscan(typed, &parsed)
		return parsed
	case []byte:
		return integerValue(string(typed))
	default:
		return 0
	}
}

func (s *session) adopt(conn *sql.Conn, connectionID int64) *bridgeError {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.state != sessionConnecting {
		_ = conn.Close()
		if s.state == sessionClosed {
			return closedError()
		}
		return connectionLostError(nil)
	}
	s.state = sessionConnected
	s.conn = conn
	s.connectionID = connectionID
	return nil
}

// operationContext is the context a statement runs under. Cancelling it is
// the interrupt: go-ora sends a break and answers ORA-01013, or drops the
// connection when the break goes unanswered.
type operationContext struct {
	ctx    context.Context
	cancel context.CancelFunc
}

func (s *session) beginStatement(operationID uint64) (*operation, *sql.Conn, *operationContext, *bridgeError) {
	ctx, cancel := context.WithCancel(context.Background())
	op, err := s.slot.begin(operationID, func(stopReason) { cancel() })
	if err != nil {
		cancel()
		return nil, nil, nil, s.failure(nil, err)
	}
	conn, failure := s.connectedConn()
	if failure != nil {
		s.slot.finish(op)
		cancel()
		return nil, nil, nil, failure
	}
	return op, conn, &operationContext{ctx: ctx, cancel: cancel}, nil
}

func (s *session) connectedConn() (*sql.Conn, *bridgeError) {
	s.mu.Lock()
	defer s.mu.Unlock()
	switch s.state {
	case sessionConnected:
		return s.conn, nil
	case sessionClosed:
		return nil, closedError()
	default:
		return nil, connectionLostError(nil)
	}
}

func (s *session) execute(operationID uint64, request executeRequest) ([]byte, *bridgeError) {
	op, conn, opCtx, failure := s.beginStatement(operationID)
	if failure != nil {
		return nil, failure
	}
	defer s.slot.finish(op)
	defer opCtx.cancel()
	op.stopAfter(secondsDuration(request.TimeoutSeconds))
	started := time.Now()
	envelope, err := s.runWithOutput(opCtx.ctx, conn, op, request)
	elapsed := time.Since(started)
	op.settle()
	if err != nil {
		return nil, s.failure(op, err)
	}
	envelope.executionTime = elapsed.Seconds()
	envelope.sessionLost = s.currentState() == sessionLost
	return envelope.appendJSON(nil), nil
}

func (s *session) explain(operationID uint64, request explainRequest) ([]byte, *bridgeError) {
	op, conn, opCtx, failure := s.beginStatement(operationID)
	if failure != nil {
		return nil, failure
	}
	defer s.slot.finish(op)
	defer opCtx.cancel()
	op.stopAfter(secondsDuration(request.TimeoutSeconds))
	started := time.Now()
	statementID := newPlanStatementID()
	lines, err := readPlan(opCtx.ctx, conn, statementID, request.SQL)
	op.settle()
	s.discardPlan(conn, statementID)
	if err != nil {
		return nil, s.failure(op, err)
	}
	envelope := planEnvelope(lines)
	envelope.executionTime = time.Since(started).Seconds()
	envelope.sessionLost = s.currentState() == sessionLost
	return envelope.appendJSON(nil), nil
}

func (s *session) discardPlan(conn *sql.Conn, statementID string) {
	if state := s.currentState(); state == sessionLost || state == sessionClosed {
		return
	}
	_, err := runUnderWatchdog(cancelDeadline, s.loseConnection, func() error {
		_, err := conn.ExecContext(context.Background(), planCleanupStatement(statementID))
		return err
	})
	if isConnectionFailure(err) {
		s.loseConnection()
	}
}

const cancelDeadline = 10 * time.Second

func (s *session) ping(operationID uint64) *bridgeError {
	op, conn, opCtx, failure := s.beginStatement(operationID)
	if failure != nil {
		return failure
	}
	defer s.slot.finish(op)
	defer opCtx.cancel()
	expired, err := runUnderWatchdog(pingDeadline, s.loseConnection, func() error {
		return pingConnection(opCtx.ctx, conn)
	})
	if expired {
		err = errPingUnanswered
	}
	op.settle()
	if err != nil {
		return s.failure(op, err)
	}
	if s.currentState() == sessionLost {
		return connectionLostError(nil)
	}
	return nil
}

func pingConnection(ctx context.Context, conn *sql.Conn) error {
	rows, err := conn.QueryContext(ctx, "SELECT 1 FROM DUAL")
	if err != nil {
		return err
	}
	defer func() { _ = rows.Close() }()
	if rows.Next() {
		var value any
		if err := rows.Scan(&value); err != nil {
			return err
		}
	}
	return rows.Err()
}

func (s *session) cancel(operationID uint64) {
	s.slot.cancel(operationID)
}

func (s *session) close() {
	s.mu.Lock()
	if s.state == sessionClosed {
		s.mu.Unlock()
		return
	}
	s.state = sessionClosed
	conn := s.conn
	s.conn = nil
	parked := s.parkedCursor
	s.parkedCursor = nil
	s.mu.Unlock()
	s.slot.close()
	s.dialer.sever()
	go s.release(conn, parked)
}

func (s *session) release(conn *sql.Conn, parked *cursor) {
	defer func() {
		_ = recover()
	}()
	// Open rows hold the connection, so it cannot close before them.
	if parked != nil {
		_ = parked.rows.Close()
		if parked.opCtx != nil {
			parked.opCtx.cancel()
		}
		s.slot.finish(parked.op)
	}
	if conn != nil {
		_ = conn.Close()
	}
	_ = s.db.Close()
}
