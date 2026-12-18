package oracle

import (
	"context"
	"database/sql"
	"fmt"
	"strings"

	goora "github.com/sijms/go-ora/v2"
)

const (
	dbmsOutputEnableStatement  = "BEGIN DBMS_OUTPUT.ENABLE(NULL); END;"
	dbmsOutputGetLineStatement = "BEGIN DBMS_OUTPUT.GET_LINE(:1, :2); END;"
	dbmsOutputMaxLines         = 10000
	dbmsOutputLineSize         = 32767
)

// runWithOutput enables DBMS_OUTPUT once per physical session, runs the
// statement, then drains the buffer line by line. Capture failures never mask
// the statement result: they surface as envelope warnings. Output produced
// before a statement error is appended to the error text, because the error
// frame has no envelope to carry it.
func (s *session) runWithOutput(ctx context.Context, conn *sql.Conn, op *operation, request executeRequest) (*resultEnvelope, error) {
	var warnings []string
	if warning := s.enableDBMSOutput(ctx, conn); warning != "" {
		warnings = append(warnings, warning)
	}
	envelope, err := runStatement(ctx, conn, op, request)
	lines, warning := s.drainDBMSOutput(ctx, conn)
	if warning != "" {
		warnings = append(warnings, warning)
	}
	if err != nil {
		if len(lines) > 0 {
			return nil, fmt.Errorf("%w\nDBMS_OUTPUT:\n%s", err, strings.Join(lines, "\n"))
		}
		return nil, err
	}
	envelope.dbmsOutput = lines
	envelope.warnings = warnings
	return envelope, nil
}

func (s *session) enableDBMSOutput(ctx context.Context, conn *sql.Conn) string {
	s.mu.Lock()
	enabled := s.dbmsOutputEnabled
	s.mu.Unlock()
	if enabled {
		return ""
	}
	if _, err := conn.ExecContext(ctx, dbmsOutputEnableStatement); err != nil {
		if isConnectionFailure(err) {
			s.loseConnection()
		}
		return "DBMS_OUTPUT could not be enabled: " + plainErrorText(err)
	}
	s.mu.Lock()
	s.dbmsOutputEnabled = true
	s.mu.Unlock()
	return ""
}

func (s *session) drainDBMSOutput(ctx context.Context, conn *sql.Conn) ([]string, string) {
	s.mu.Lock()
	enabled := s.dbmsOutputEnabled
	s.mu.Unlock()
	if !enabled {
		return nil, ""
	}
	var lines []string
	for len(lines) < dbmsOutputMaxLines {
		var line sql.NullString
		var status int64
		_, err := conn.ExecContext(ctx, dbmsOutputGetLineStatement,
			goora.Out{Dest: &line, Size: dbmsOutputLineSize},
			goora.Out{Dest: &status},
		)
		if err != nil {
			if isConnectionFailure(err) {
				s.loseConnection()
			}
			return lines, "DBMS_OUTPUT could not be read: " + plainErrorText(err)
		}
		if status != 0 {
			return lines, ""
		}
		lines = append(lines, line.String)
	}
	return lines, fmt.Sprintf("DBMS_OUTPUT was truncated at %d lines", dbmsOutputMaxLines)
}
