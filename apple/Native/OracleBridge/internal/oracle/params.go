package oracle

import (
	"regexp"
	"strings"
	"time"

	goora "github.com/sijms/go-ora/v2"
)

const (
	expectDecimal   = "decimal"
	expectTimestamp = "timestamp"
	expectBoolean   = "boolean"
)

// bindParameters converts protocol cells to driver arguments for :1..:n.
// Oracle infers each bind type from the Go value, so text that is plainly a
// number, a boolean or an ISO timestamp is sent as that type; everything
// else stays text and Oracle converts it against the target column. A text
// cell that only looks numeric because of leading zeros stays text, so codes
// like '007' are not silently turned into 7.
func bindParameters(values []cell) ([]any, *bridgeError) {
	arguments := make([]any, len(values))
	for index, value := range values {
		argument, failure := bindParameter(index+1, value)
		if failure != nil {
			return nil, failure
		}
		arguments[index] = argument
	}
	return arguments, nil
}

func bindParameter(position int, value cell) (any, *bridgeError) {
	switch value.kind {
	case cellNull:
		return nil, nil
	case cellBytes:
		return value.bytes, nil
	default:
		return convertTextParameter(position, value.text)
	}
}

var decimalPattern = regexp.MustCompile(`^[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?$`)

func convertTextParameter(position int, text string) (any, *bridgeError) {
	trimmed := strings.TrimSpace(text)
	if instant, ok := parseTimestampParameter(trimmed); ok {
		return instant, nil
	}
	switch strings.ToUpper(trimmed) {
	case "TRUE":
		return goora.PLBool(true), nil
	case "FALSE":
		return goora.PLBool(false), nil
	}
	if isPlainDecimal(trimmed) {
		number, err := goora.NewNumberFromString(trimmed)
		if err != nil {
			return nil, parameterError(position, expectDecimal, text)
		}
		return number, nil
	}
	return text, nil
}

// isPlainDecimal accepts canonical decimal text only: no leading zeros on a
// multi-digit integer part, no bare sign, no thousands separators.
func isPlainDecimal(text string) bool {
	if !decimalPattern.MatchString(text) {
		return false
	}
	body := strings.TrimPrefix(strings.TrimPrefix(text, "+"), "-")
	integerPart := body
	if index := strings.IndexAny(body, ".eE"); index >= 0 {
		integerPart = body[:index]
	}
	if len(integerPart) > 1 && strings.HasPrefix(integerPart, "0") {
		return false
	}
	return true
}

var timestampParameterLayouts = []string{
	"2006-01-02 15:04:05.999999999 -07:00",
	"2006-01-02T15:04:05.999999999-07:00",
	"2006-01-02 15:04:05.999999999",
	"2006-01-02T15:04:05.999999999",
	"2006-01-02 15:04:05",
	"2006-01-02",
}

// parseTimestampParameter only claims text with a full ISO date (and, when a
// clock is present, a full clock), so ordinary strings are never hijacked.
func parseTimestampParameter(text string) (time.Time, bool) {
	if len(text) < len("2006-01-02") || text[4] != '-' || text[7] != '-' {
		return time.Time{}, false
	}
	if !isDigits(text[0:4]) || !isDigits(text[5:7]) || !isDigits(text[8:10]) {
		return time.Time{}, false
	}
	for _, layout := range timestampParameterLayouts {
		if instant, err := time.Parse(layout, text); err == nil {
			// time.Parse rolls overflow dates forward in some layouts;
			// require the calendar fields to survive the round trip.
			if instant.Format("2006-01-02") == text[0:10] {
				return instant, true
			}
			return time.Time{}, false
		}
	}
	return time.Time{}, false
}

func isDigits(text string) bool {
	if text == "" {
		return false
	}
	for index := 0; index < len(text); index++ {
		if text[index] < '0' || text[index] > '9' {
			return false
		}
	}
	return true
}
