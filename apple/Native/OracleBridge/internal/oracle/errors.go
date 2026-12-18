package oracle

import (
	"context"
	"crypto/tls"
	"crypto/x509"
	"database/sql"
	"database/sql/driver"
	"encoding/json"
	"errors"
	"io"
	"net"
	"regexp"
	"strconv"
	"strings"
	"syscall"

	"github.com/sijms/go-ora/v2/network"
)

const (
	kindServer         = "server"
	kindCancelled      = "cancelled"
	kindTimeout        = "timeout"
	kindConnectionLost = "connectionLost"
	kindClosed         = "closed"
	kindParameter      = "parameter"
	kindTLS            = "tls"
	kindConfiguration  = "configuration"
	kindConnect        = "connect"
	kindInternal       = "internal"
)

const (
	tlsFailureOther             = 0
	tlsFailureUntrusted         = 1
	tlsFailureHostnameMismatch  = 2
	tlsFailurePlaintextServer   = 3
	tlsFailureClientCertificate = 4
)

// ORA-01013: user requested cancel of current operation.
const oracleStatementCancelledCode = 1013

type bridgeError struct {
	Kind      string `json:"kind"`
	Code      int    `json:"code"`
	Position  int    `json:"position"`
	Message   string `json:"message"`
	Parameter int    `json:"parameter"`
	Expected  string `json:"expected"`
}

func (e *bridgeError) Error() string {
	if e.Message == "" {
		return e.Kind
	}
	return e.Kind + ": " + e.Message
}

func (e *bridgeError) encoded() []byte {
	data, err := json.Marshal(e)
	if err != nil {
		return []byte(`{"kind":"internal","code":0,"position":0,"message":"","parameter":0,"expected":""}`)
	}
	return data
}

func internalError(message string) *bridgeError {
	return &bridgeError{Kind: kindInternal, Message: message}
}

func configurationError(message string) *bridgeError {
	return &bridgeError{Kind: kindConfiguration, Message: message}
}

func closedError() *bridgeError {
	return &bridgeError{Kind: kindClosed}
}

func connectionLostError(cause error) *bridgeError {
	return &bridgeError{Kind: kindConnectionLost, Message: plainErrorText(cause)}
}

func tlsError(code int, cause error) *bridgeError {
	return &bridgeError{Kind: kindTLS, Code: code, Message: plainErrorText(cause)}
}

func stoppedError(reason stopReason) *bridgeError {
	switch reason {
	case stopTimedOut:
		return &bridgeError{Kind: kindTimeout}
	case stopClosed:
		return closedError()
	default:
		return &bridgeError{Kind: kindCancelled}
	}
}

func parameterError(position int, expected string, text string) *bridgeError {
	return &bridgeError{Kind: kindParameter, Parameter: position, Expected: expected, Message: text}
}

func plainErrorText(err error) string {
	if err == nil {
		return ""
	}
	text := err.Error()
	text = strings.ReplaceAll(text, driver.ErrBadConn.Error()+": ", "")
	// go-ora appends " error occur at position: N"; the position travels in its own field.
	if index := strings.LastIndex(text, " error occur at position: "); index >= 0 {
		text = text[:index]
	}
	return text
}

var oraCodePattern = regexp.MustCompile(`ORA-(\d{1,5})`)

// oracleErrorCode extracts the numeric ORA code. The typed network error is
// preferred; the message scan covers errors go-ora wraps as plain text.
func oracleErrorCode(err error) (int, int, bool) {
	var failure *network.OracleError
	if errors.As(err, &failure) {
		position := failure.ErrPos()
		if position < 0 {
			position = 0
		}
		return failure.ErrCode, position, true
	}
	match := oraCodePattern.FindStringSubmatch(plainErrorText(err))
	if match == nil {
		return 0, 0, false
	}
	code, convErr := strconv.Atoi(match[1])
	if convErr != nil {
		return 0, 0, false
	}
	return code, 0, true
}

func serverError(err error) (*bridgeError, bool) {
	code, position, ok := oracleErrorCode(err)
	if !ok {
		return nil, false
	}
	return &bridgeError{
		Kind:     kindServer,
		Code:     code,
		Position: position,
		Message:  plainErrorText(err),
	}, true
}

// Codes after which the Oracle session is gone, so the helper session must be
// reported lost instead of reused. Mirrors the driver's own bad-connection set.
func isSessionEndingCode(code int) bool {
	switch code {
	case 28, 1001, 1012, 1033, 1034, 1089, 3113, 3114, 3135, 12528, 12537:
		return true
	default:
		return false
	}
}

type cleanupFailure struct {
	cleanup   error
	statement error
}

func (f *cleanupFailure) Error() string {
	return f.cleanup.Error()
}

func (f *cleanupFailure) Unwrap() []error {
	return []error{f.cleanup, f.statement}
}

func joinCleanupFailure(statementErr error, cleanupErr error) error {
	if !isConnectionFailure(cleanupErr) {
		return statementErr
	}
	if statementErr == nil {
		return cleanupErr
	}
	return &cleanupFailure{cleanup: cleanupErr, statement: statementErr}
}

func cleanupInto(err *error, cleanup func() error) {
	*err = joinCleanupFailure(*err, cleanup())
}

func isConnectionFailure(err error) bool {
	if err == nil {
		return false
	}
	if errors.Is(err, driver.ErrBadConn) || errors.Is(err, sql.ErrConnDone) ||
		errors.Is(err, errPingUnanswered) || errors.Is(err, errDialerSevered) || errors.Is(err, network.ErrConnReset) {
		return true
	}
	if code, _, ok := oracleErrorCode(err); ok && isSessionEndingCode(code) {
		return true
	}
	if errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) || errors.Is(err, net.ErrClosed) {
		return true
	}
	var networkFailure net.Error
	return errors.As(err, &networkFailure)
}

func classifyError(err error) *bridgeError {
	if isConnectionFailure(err) {
		if failure, ok := serverError(err); ok {
			// Keep the ORA code visible while still marking the session lost
			// through the caller; the kind stays server for a coded error.
			return failure
		}
		return connectionLostError(err)
	}
	var classified *bridgeError
	if errors.As(err, &classified) {
		return classified
	}
	if failure, ok := serverError(err); ok {
		return failure
	}
	return internalError(plainErrorText(err))
}

func classifyConnectError(err error) *bridgeError {
	if failure, ok := serverError(err); ok {
		return failure
	}
	if code, ok := certificateFailureCode(err); ok {
		return tlsError(code, err)
	}
	var recordHeader tls.RecordHeaderError
	if errors.As(err, &recordHeader) {
		return tlsError(tlsFailurePlaintextServer, err)
	}
	if isPlaintextHangUp(err) && looksLikeTLSFailure(err) {
		return tlsError(tlsFailurePlaintextServer, err)
	}
	return &bridgeError{Kind: kindConnect, Message: plainErrorText(err)}
}

func looksLikeTLSFailure(err error) bool {
	text := strings.ToLower(plainErrorText(err))
	return strings.Contains(text, "tls") || strings.Contains(text, "certificate") ||
		strings.Contains(text, "handshake")
}

func certificateFailureCode(err error) (int, bool) {
	var hostname x509.HostnameError
	if errors.As(err, &hostname) {
		return tlsFailureHostnameMismatch, true
	}
	var verification *tls.CertificateVerificationError
	if errors.As(err, &verification) {
		return tlsFailureUntrusted, true
	}
	var unknownAuthority x509.UnknownAuthorityError
	if errors.As(err, &unknownAuthority) {
		return tlsFailureUntrusted, true
	}
	var invalid x509.CertificateInvalidError
	if errors.As(err, &invalid) {
		return tlsFailureUntrusted, true
	}
	return 0, false
}

func isPlaintextHangUp(err error) bool {
	return errors.Is(err, io.EOF) || errors.Is(err, io.ErrUnexpectedEOF) || errors.Is(err, syscall.ECONNRESET)
}

func resolveFailure(state sessionState, reason stopReason, err error) *bridgeError {
	if state == sessionClosed || errors.Is(err, errSlotClosed) {
		return closedError()
	}
	if errors.Is(err, errOperationDroppedWhileQueued) {
		return stoppedError(stopCancelled)
	}
	if reason != stopNone &&
		(errors.Is(err, errOperationStopped) || errors.Is(err, context.Canceled) ||
			errors.Is(err, context.DeadlineExceeded) || isStatementCancelledByServer(err) ||
			errors.Is(err, network.ErrConnReset)) {
		return stoppedError(reason)
	}
	classified := classifyError(err)
	if classified.Kind == kindConnectionLost {
		return classified
	}
	if state == sessionLost && !isConnectionFailure(err) {
		// A coded server error keeps its code; anything else on a lost
		// session is reported as the loss itself.
		if _, ok := serverError(err); !ok {
			return connectionLostError(err)
		}
	}
	return classified
}

func isStatementCancelledByServer(err error) bool {
	code, _, ok := oracleErrorCode(err)
	return ok && code == oracleStatementCancelledCode
}

func connectFailure(connectContext context.Context, err error) *bridgeError {
	switch {
	case errors.Is(connectContext.Err(), context.DeadlineExceeded):
		return stoppedError(stopTimedOut)
	case errors.Is(connectContext.Err(), context.Canceled):
		return stoppedError(stopCancelled)
	}
	return classifyConnectError(err)
}
