package oracle

import (
	"encoding/json"
	"net"
	"net/url"
	"strconv"
	"strings"
	"time"
)

const defaultConnectTimeout = 30 * time.Second

const (
	roleNormal  = "normal"
	roleSysDBA  = "sysdba"
	roleSysOper = "sysoper"
)

type connectionConfig struct {
	Host                  string  `json:"host"`
	Port                  int     `json:"port"`
	Username              string  `json:"username"`
	Password              string  `json:"password"`
	ServiceName           string  `json:"serviceName"`
	SID                   string  `json:"sid"`
	Role                  string  `json:"role"`
	Schema                string  `json:"schema"`
	TLSMode               string  `json:"tlsMode"`
	TLSServerName         string  `json:"tlsServerName"`
	CACertificatePath     string  `json:"caCertificatePath"`
	ClientCertificatePath string  `json:"clientCertificatePath"`
	ClientKeyPath         string  `json:"clientKeyPath"`
	ConnectTimeoutSeconds float64 `json:"connectTimeoutSeconds"`
}

func parseConnectionConfig(data []byte) (connectionConfig, *bridgeError) {
	var config connectionConfig
	if err := json.Unmarshal(data, &config); err != nil {
		return connectionConfig{}, internalError(err.Error())
	}
	if failure := config.validate(); failure != nil {
		return connectionConfig{}, failure
	}
	return config, nil
}

func (c connectionConfig) validate() *bridgeError {
	switch {
	case c.hostName() == "":
		return configurationError("host")
	case c.Port < 1 || c.Port > 65535:
		return configurationError("port")
	case strings.TrimSpace(c.Username) == "":
		return configurationError("username")
	case strings.TrimSpace(c.ServiceName) == "" && strings.TrimSpace(c.SID) == "":
		return configurationError("serviceName")
	case strings.TrimSpace(c.ServiceName) != "" && strings.TrimSpace(c.SID) != "":
		return configurationError("serviceName")
	case !isKnownRole(c.role()):
		return configurationError("role")
	case !isKnownTLSMode(c.tlsMode()):
		return configurationError("tlsMode")
	case c.hasClientCertificatePath() != c.hasClientKeyPath():
		return configurationError("clientCertificate")
	case c.ConnectTimeoutSeconds < 0:
		return configurationError("connectTimeoutSeconds")
	}
	return nil
}

func isKnownRole(role string) bool {
	switch role {
	case roleNormal, roleSysDBA, roleSysOper:
		return true
	default:
		return false
	}
}

func (c connectionConfig) role() string {
	role := strings.ToLower(strings.TrimSpace(c.Role))
	if role == "" {
		return roleNormal
	}
	return role
}

func (c connectionConfig) tlsMode() string {
	mode := strings.TrimSpace(c.TLSMode)
	if mode == "" {
		return tlsModeDisabled
	}
	return mode
}

func (c connectionConfig) hostName() string {
	host := strings.TrimSpace(c.Host)
	if strings.HasPrefix(host, "[") && strings.HasSuffix(host, "]") {
		return host[1 : len(host)-1]
	}
	return host
}

func (c connectionConfig) hasClientCertificatePath() bool {
	return strings.TrimSpace(c.ClientCertificatePath) != ""
}

func (c connectionConfig) hasClientKeyPath() bool {
	return strings.TrimSpace(c.ClientKeyPath) != ""
}

func (c connectionConfig) hasClientCertificate() bool {
	return c.hasClientCertificatePath() && c.hasClientKeyPath()
}

func (c connectionConfig) connectTimeout() time.Duration {
	if c.ConnectTimeoutSeconds <= 0 {
		return defaultConnectTimeout
	}
	return time.Duration(c.ConnectTimeoutSeconds * float64(time.Second))
}

// connectionURL builds the go-ora DSN. The password only ever travels inside
// this string to the driver; it is never logged or returned in an error.
// net/url escaping is used instead of go-ora's BuildUrl, which leaves "@" in
// a password unescaped.
func (c connectionConfig) connectionURL() string {
	options := url.Values{}
	// Always set the privilege explicitly: go-ora defaults SYS to SYSDBA,
	// which would silently widen a normal-role SYS login.
	options.Set("DBA PRIVILEGE", dbaPrivilegeOption(c.role()))
	options.Set("CONNECT TIMEOUT", strconv.Itoa(int(c.connectTimeout().Seconds())))
	options.Set("PREFETCH_ROWS", "100")
	options.Set("PROGRAM", "TablePro")
	options.Set("LOB FETCH", "INLINE")
	options.Set("SSL", "false")
	options.Set("SSL VERIFY", "true")
	if c.tlsMode() != tlsModeDisabled {
		options.Set("SSL", "true")
		// Verification is done by the tls.Config handed to the connector;
		// go-ora's own flag only mirrors it.
		if c.tlsMode() == tlsModePreferred || c.tlsMode() == tlsModeRequired {
			options.Set("SSL VERIFY", "false")
		}
	}
	service := strings.TrimSpace(c.ServiceName)
	if sid := strings.TrimSpace(c.SID); sid != "" {
		// The service slot stays empty and SID travels as an option, which is
		// how go-ora switches the connect descriptor to (SID=...).
		options.Set("SID", sid)
		service = ""
	}
	dsn := url.URL{
		Scheme:   "oracle",
		User:     url.UserPassword(c.Username, c.Password),
		Host:     net.JoinHostPort(c.hostName(), strconv.Itoa(c.Port)),
		Path:     "/" + service,
		RawQuery: options.Encode(),
	}
	if escaped := url.PathEscape(service); escaped != service {
		dsn.RawPath = "/" + escaped
	}
	return dsn.String()
}

func dbaPrivilegeOption(role string) string {
	switch role {
	case roleSysDBA:
		return "SYSDBA"
	case roleSysOper:
		return "SYSOPER"
	default:
		// Any value go-ora does not recognize maps to NONE, overriding its
		// SYS-implies-SYSDBA default.
		return "NONE"
	}
}
