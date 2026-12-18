package oracle

import (
	"strings"
	"unicode"
)

// Statements whose result is a row count rather than a result set: DML, DDL,
// DCL, transaction control and PL/SQL blocks. Everything else goes through
// Query so SELECT, WITH, TABLE and VALUES keep their rows.
var rowCountingKeywords = map[string]struct{}{
	"INSERT": {}, "UPDATE": {}, "DELETE": {}, "MERGE": {},
	"CREATE": {}, "ALTER": {}, "DROP": {}, "TRUNCATE": {}, "RENAME": {},
	"GRANT": {}, "REVOKE": {}, "COMMENT": {}, "ANALYZE": {}, "AUDIT": {}, "NOAUDIT": {},
	"COMMIT": {}, "ROLLBACK": {}, "SAVEPOINT": {}, "SET": {}, "LOCK": {},
	"BEGIN": {}, "DECLARE": {}, "CALL": {}, "EXPLAIN": {},
}

func routesToExec(statement string) bool {
	_, counts := rowCountingKeywords[leadingKeyword(statement)]
	return counts
}

// isPLSQLBlock reports whether the statement can write to DBMS_OUTPUT.
func isPLSQLBlock(statement string) bool {
	switch leadingKeyword(statement) {
	case "BEGIN", "DECLARE", "CALL":
		return true
	default:
		return false
	}
}

func leadingKeyword(statement string) string {
	rest := statement
	for {
		rest = strings.TrimLeftFunc(rest, isStatementPadding)
		switch {
		case strings.HasPrefix(rest, "--"):
			lineEnd := strings.IndexAny(rest, "\r\n")
			if lineEnd < 0 {
				return ""
			}
			rest = rest[lineEnd+1:]
		case strings.HasPrefix(rest, "/*"):
			commentEnd := strings.Index(rest[2:], "*/")
			if commentEnd < 0 {
				return ""
			}
			rest = rest[commentEnd+4:]
		default:
			return strings.ToUpper(identifierPrefix(rest))
		}
	}
}

func isStatementPadding(character rune) bool {
	return unicode.IsSpace(character) || character == '\uFEFF' || character == '(' || character == ';'
}

func identifierPrefix(text string) string {
	end := 0
	for end < len(text) && isIdentifierByte(text[end]) {
		end++
	}
	return text[:end]
}

func isIdentifierByte(character byte) bool {
	switch {
	case character >= 'a' && character <= 'z', character >= 'A' && character <= 'Z', character >= '0' && character <= '9':
		return true
	default:
		return character == '_' || character == '#' || character == '$'
	}
}

// trimStatementTerminator drops a trailing semicolon or slash terminator the
// editor may have kept. PL/SQL blocks keep their final END; so only a lone
// terminator after the last meaningful token is removed by callers that wrap
// the statement (EXPLAIN PLAN).
func trimStatementTerminator(statement string) string {
	trimmed := strings.TrimSpace(statement)
	trimmed = strings.TrimSuffix(trimmed, "/")
	return strings.TrimRight(strings.TrimSpace(trimmed), "; \t\r\n")
}
