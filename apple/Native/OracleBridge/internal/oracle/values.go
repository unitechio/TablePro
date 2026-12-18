package oracle

import (
	"database/sql"
	"fmt"
	"math"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"
)

// Oracle DATE always carries a time of day, so it formats like a timestamp
// without a fraction. TIMESTAMP keeps its fraction; the TZ variants keep the
// offset the driver decoded.
const (
	dateLayout      = "2006-01-02 15:04:05"
	timestampLayout = "2006-01-02 15:04:05.999999999"
)

type columnInfo struct {
	name             string
	databaseTypeName string
	precision        int64
	scale            int64
	hasDecimalSize   bool
}

func describeColumn(columnType *sql.ColumnType) columnInfo {
	precision, scale, hasDecimalSize := columnType.DecimalSize()
	return columnInfo{
		name:             columnType.Name(),
		databaseTypeName: normalizeTypeName(columnType.DatabaseTypeName()),
		precision:        precision,
		scale:            scale,
		hasDecimalSize:   hasDecimalSize,
	}
}

// go-ora reports the wire type name, not the SQL type name: VARCHAR2 and
// NVARCHAR2 both arrive as NCHAR, CLOB as OCIClobLocator, and so on. The
// charset form that would split VARCHAR2 from NVARCHAR2 is not exposed, so
// both report as VARCHAR2.
func normalizeTypeName(wireName string) string {
	switch strings.ToUpper(wireName) {
	case "NCHAR", "VARCHAR":
		return "VARCHAR2"
	case "CHAR", "CHARZ":
		return "CHAR"
	case "OCICLOBLOCATOR":
		return "CLOB"
	case "OCIBLOBLOCATOR":
		return "BLOB"
	case "OCIFILELOCATOR":
		return "BFILE"
	case "TIMESTAMPDTY":
		return "TIMESTAMP"
	case "TIMESTAMPTZ_DTY", "TIMESTAMPTZ":
		return "TIMESTAMP WITH TIME ZONE"
	case "TIMESTAMPLTZ_DTY", "TIMESTAMPELTZ":
		return "TIMESTAMP WITH LOCAL TIME ZONE"
	case "INTERVALYM_DTY", "INTERVALYM":
		return "INTERVAL YEAR TO MONTH"
	case "INTERVALDS_DTY", "INTERVALDS":
		return "INTERVAL DAY TO SECOND"
	case "IBFLOAT", "BFLOAT":
		return "BINARY_FLOAT"
	case "IBDOUBLE", "BDOUBLE":
		return "BINARY_DOUBLE"
	case "LONGVARCHAR":
		return "LONG"
	case "LONGRAW", "LONGVARRAW", "VARRAW":
		return "LONG RAW"
	case "BOOLEAN":
		return "BOOLEAN"
	default:
		return strings.ToUpper(wireName)
	}
}

func (c columnInfo) reportedTypeName() string {
	if c.databaseTypeName == "NUMBER" && c.hasDecimalSize && c.precision > 0 {
		if c.scale != 0 {
			return fmt.Sprintf("NUMBER(%d,%d)", c.precision, c.scale)
		}
		return fmt.Sprintf("NUMBER(%d)", c.precision)
	}
	return c.databaseTypeName
}

// classification is the coarse family the client uses for editing and
// alignment; empty means the reported type name already says it.
func (c columnInfo) classification() string {
	switch c.databaseTypeName {
	case "VARCHAR2", "CHAR", "CLOB", "LONG", "ROWID", "UROWID":
		return "TEXT"
	case "NUMBER":
		return "DECIMAL"
	case "BINARY_FLOAT", "BINARY_DOUBLE":
		return "DOUBLE"
	case "DATE", "TIMESTAMP", "TIMESTAMP WITH TIME ZONE", "TIMESTAMP WITH LOCAL TIME ZONE":
		return "TIMESTAMP"
	case "BLOB", "RAW", "LONG RAW", "BFILE":
		return "BLOB"
	case "BOOLEAN":
		return "BOOLEAN"
	default:
		return ""
	}
}

func (c columnInfo) isLob() bool {
	switch c.databaseTypeName {
	case "BLOB", "CLOB", "LONG", "LONG RAW":
		return true
	default:
		return false
	}
}

func (c columnInfo) holdsText() bool {
	switch c.databaseTypeName {
	case "VARCHAR2", "CHAR", "CLOB", "LONG", "ROWID", "UROWID",
		"INTERVAL YEAR TO MONTH", "INTERVAL DAY TO SECOND", "NUMBER":
		return true
	default:
		return false
	}
}

func formatValue(value any, column columnInfo) cell {
	switch typed := value.(type) {
	case nil:
		return nullCell()
	case int64:
		return textCell(strconv.FormatInt(typed, 10))
	case float64:
		return textCell(formatFloat(typed, column.floatBitSize()))
	case float32:
		return textCell(formatFloat(float64(typed), 32))
	case bool:
		return textCell(formatBoolean(typed))
	case time.Time:
		return textCell(formatTemporal(typed, column.databaseTypeName))
	case []byte:
		if column.holdsText() {
			return textCell(decodeText(typed))
		}
		return bytesCell(typed)
	case string:
		// NUMBER arrives as exact decimal text from go-ora; keep it verbatim
		// so no precision is lost through a float.
		return textCell(decodeText([]byte(typed)))
	default:
		return textCell(fmt.Sprint(typed))
	}
}

func (c columnInfo) floatBitSize() int {
	if c.databaseTypeName == "BINARY_FLOAT" {
		return 32
	}
	return 64
}

func formatBoolean(value bool) string {
	if value {
		return "TRUE"
	}
	return "FALSE"
}

func formatFloat(value float64, bitSize int) string {
	switch {
	case math.IsNaN(value):
		return "NaN"
	case math.IsInf(value, 1):
		return "Infinity"
	case math.IsInf(value, -1):
		return "-Infinity"
	}
	magnitude := math.Abs(value)
	if value == 0 || (magnitude >= 1e-7 && magnitude < 1e21) {
		return strconv.FormatFloat(value, 'f', -1, bitSize)
	}
	return compactExponent(strconv.FormatFloat(value, 'e', -1, bitSize))
}

func compactExponent(scientific string) string {
	marker := strings.IndexByte(scientific, 'e')
	if marker < 0 || marker+2 > len(scientific) {
		return scientific
	}
	mantissa, sign, digits := scientific[:marker], scientific[marker+1], scientific[marker+2:]
	digits = strings.TrimLeft(digits, "0")
	if digits == "" {
		digits = "0"
	}
	return mantissa + "e" + string(sign) + digits
}

func formatTemporal(value time.Time, databaseTypeName string) string {
	switch databaseTypeName {
	case "DATE":
		return value.Format(dateLayout)
	case "TIMESTAMP WITH TIME ZONE":
		return value.Format(timestampLayout + " -07:00")
	default:
		return value.Format(timestampLayout)
	}
}

func decodeText(data []byte) string {
	if utf8.Valid(data) {
		return string(data)
	}
	return strings.ToValidUTF8(string(data), string(utf8.RuneError))
}

func trimIncompleteRune(data []byte) []byte {
	start := len(data) - 1
	for start >= 0 && len(data)-start < utf8.UTFMax && !utf8.RuneStart(data[start]) {
		start--
	}
	if start < 0 || utf8.FullRune(data[start:]) {
		return data
	}
	return data[:start]
}
