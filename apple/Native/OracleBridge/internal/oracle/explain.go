package oracle

import (
	"context"
	"crypto/rand"
	"database/sql"
	"strings"
)

const (
	planColumnName     = "QUERY PLAN"
	planColumnTypeName = "VARCHAR2"
)

func newPlanStatementID() string {
	return "TABLEPRO_" + rand.Text()
}

func explainStatement(statementID string, statement string) string {
	return "EXPLAIN PLAN SET STATEMENT_ID = " + quoteLiteral(statementID) + " FOR " + trimStatementTerminator(statement)
}

// DBMS_XPLAN.DISPLAY renders the plan Oracle itself would show in SQL*Plus,
// including predicates and notes, so the helper does not re-render PLAN_TABLE.
func planQuery(statementID string) string {
	return "SELECT PLAN_TABLE_OUTPUT FROM TABLE(DBMS_XPLAN.DISPLAY('PLAN_TABLE', " +
		quoteLiteral(statementID) + ", 'ALL'))"
}

func planCleanupStatement(statementID string) string {
	return "DELETE FROM PLAN_TABLE WHERE STATEMENT_ID = " + quoteLiteral(statementID)
}

func quoteLiteral(text string) string {
	return "'" + strings.ReplaceAll(text, "'", "''") + "'"
}

func planEnvelope(lines []string) *resultEnvelope {
	envelope := tabularEnvelope([]columnInfo{{name: planColumnName, databaseTypeName: planColumnTypeName}})
	for _, line := range lines {
		envelope.rows = append(envelope.rows, []cell{textCell(line)})
	}
	return envelope
}

func readPlan(ctx context.Context, conn *sql.Conn, statementID string, statement string) (lines []string, err error) {
	if _, err := conn.ExecContext(ctx, explainStatement(statementID, statement)); err != nil {
		return nil, err
	}
	rows, err := conn.QueryContext(ctx, planQuery(statementID))
	if err != nil {
		return nil, err
	}
	defer cleanupInto(&err, rows.Close)
	for rows.Next() {
		var line any
		if err := rows.Scan(&line); err != nil {
			return nil, err
		}
		lines = append(lines, textValue(line))
	}
	return lines, rows.Err()
}
