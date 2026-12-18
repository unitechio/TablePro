//! The Oracle driver: a helper process speaking to the server through
//! the pure-Go go-ora client, one session for the workspace and one
//! per editor tab. The database field of a connection is the service
//! name; a `sid:` prefix makes it a SID instead, and a username
//! ending in `as sysdba` or `as sysoper` asks for that privilege. An
//! SSH forward reaches the helper through a loopback relay, since the
//! helper dials TCP itself.

mod catalog;
mod connection;
mod ddl;
mod dialect;
mod dump;
mod editor;
mod protocol;
mod relay;
mod types;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use secrecy::ExposeSecret;
use tablepro_core::meta::ObjectKind;
use tablepro_core::plan::{ExplainPlanFormat, ExplainVariant};
use tablepro_core::{
    AuthMode, CommitResolutionSupport, ConfigError, ConnectOptions, ConnectTarget, Connection, Credentials, DataModel,
    DatabaseDriver, DriverCapabilities, DriverError, EndpointKind, EstimateQuality, ReadOnlyEnforcement,
    ScriptExecution, ServerInfo, ServerNameOverride, StatementStop, TlsCapabilities, TlsMode, Transport,
    TransportClass, TransportRoute, UnsupportedFeature, WriteAtomicity,
};
use tokio_util::sync::CancellationToken;

use connection::OracleConnection;
use protocol::{ConnectConfig, OracleClient};
use relay::Relay;

pub use dialect::OracleDialect;

const TLS_MODES: &[TlsMode] = &[TlsMode::Disable, TlsMode::Require, TlsMode::VerifyFull];
const OBJECT_KINDS: &[ObjectKind] = &[
    ObjectKind::Table,
    ObjectKind::PartitionedTable,
    ObjectKind::View,
    ObjectKind::MaterializedView,
    ObjectKind::Sequence,
    ObjectKind::Function,
    ObjectKind::Procedure,
    ObjectKind::Trigger,
];

static TLS_CAPABILITIES: TlsCapabilities = TlsCapabilities {
    modes: TLS_MODES,
    // A plain listener on 1521 is the usual Oracle setup; TCPS
    // listeners answer on 2484.
    default_mode: TlsMode::Disable,
    tls_ports: &[2484],
    ca_file: true,
    client_identity: true,
    server_name_override: ServerNameOverride::AnyRoute,
};

static CAPABILITIES: DriverCapabilities = DriverCapabilities {
    data_model: DataModel::Relational,
    endpoint: EndpointKind::Network { default_port: 1521 },
    auth_modes: &[AuthMode::Password],
    username_required: true,
    tls: Some(TLS_CAPABILITIES),
    // Oracle has no read-only session; a read-only transaction is set
    // per export, and the editor and save paths guard the rest.
    read_only: ReadOnlyEnforcement::ClientGuard,
    dml_writes: WriteAtomicity::Transactional,
    // DDL commits implicitly, before and after itself.
    ddl_writes: WriteAtomicity::StatementByStatement,
    script_execution: ScriptExecution::SingleStatement,
    commit_resolution: CommitResolutionSupport::Unavailable,
    row_count_estimate: EstimateQuality::Statistics,
    object_kinds: OBJECT_KINDS,
    // A service name or a SID is what the listener routes by.
    database_required: true,
    network_options: &[],
    statement_stop: StatementStop::Server,
};

static EXPLAIN_VARIANTS: &[ExplainVariant] = &[ExplainVariant::driver(
    "explain",
    "Explain Plan",
    ExplainPlanFormat::ORACLE_PLAN_ROWS,
    false,
)];

#[derive(Debug, Default, Clone, Copy)]
pub struct OracleDriver;

#[async_trait]
impl DatabaseDriver for OracleDriver {
    fn id(&self) -> &'static str {
        "oracle"
    }
    fn display_name(&self) -> &'static str {
        "Oracle"
    }
    fn capabilities(&self) -> &'static DriverCapabilities {
        &CAPABILITIES
    }
    fn explain_variants(&self) -> &'static [ExplainVariant] {
        EXPLAIN_VARIANTS
    }

    async fn connect(
        &self,
        options: ConnectOptions,
        cancel: CancellationToken,
    ) -> Result<Arc<dyn Connection>, DriverError> {
        let ConnectTarget::Network(target) = options.target else {
            return Err(DriverError::Unsupported {
                feature: UnsupportedFeature::DatabaseFile,
            });
        };
        target
            .tls
            .validate(&TLS_CAPABILITIES, target.transport.kind().class())?;
        target
            .options
            .validate(&CAPABILITIES, target.transport.kind().class())?;
        // The helper dials a TCP address itself. A plain endpoint is
        // dialled as it stands; an SSH forward, in-process on Windows
        // or a socket the system OpenSSH client listens on, is carried
        // by a loopback relay the helper dials instead, kept for the
        // connection's whole life so every later helper client shares
        // it. A local socket server is not an Oracle endpoint, and is
        // refused rather than bypassed.
        let (host, port, relay) = match target.transport.route() {
            TransportRoute::Tcp(endpoint) => (endpoint.host().to_owned(), endpoint.port(), None),
            TransportRoute::InProcess => relayed(&target.transport)?,
            TransportRoute::UnixSocket(_)
                if target.transport.kind().class() == TransportClass::SshForward =>
            {
                relayed(&target.transport)?
            }
            TransportRoute::UnixSocket(_) => {
                return Err(DriverError::Config(ConfigError::NetworkOptionUnsupported));
            }
        };
        let Credentials::Password {
            ref username,
            ref password,
        } = target.credentials
        else {
            return Err(DriverError::Config(ConfigError::AuthModeUnsupported));
        };
        let parsed = parse_connect_fields(target.database.as_deref(), username)?;
        let identity = target.tls.client_identity.as_ref();
        let config = ConnectConfig {
            host,
            port,
            username: parsed.username.clone(),
            password: password.expose_secret().to_owned(),
            service_name: parsed.service_name,
            sid: parsed.sid,
            role: parsed.role,
            // Unqualified names resolve to the login's own schema.
            schema: parsed.username.to_ascii_uppercase(),
            // VerifyCa is not in TLS_MODES, so `validate` rejects it
            // before we reach here; fold it in with the strictest mode.
            tls_mode: match target.tls.mode {
                TlsMode::Disable => "disabled",
                TlsMode::Prefer => "preferred",
                TlsMode::Require => "required",
                TlsMode::VerifyCa | TlsMode::VerifyFull | TlsMode::Strict => "verifyIdentity",
            }
            .to_owned(),
            // Through the relay the dialled address is loopback, so the
            // name TLS sends and checks stays the service's own.
            tls_server_name: target.tls_server_name().to_owned(),
            ca_certificate_path: target
                .tls
                .ca_file
                .as_ref()
                .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
            client_certificate_path: identity.map_or_else(String::new, |identity| {
                identity.certificate.to_string_lossy().into_owned()
            }),
            client_key_path: identity.map_or_else(String::new, |identity| identity.key.to_string_lossy().into_owned()),
            connect_timeout_seconds: options.liveness.login_timeout.as_secs_f64(),
        };
        let mut client = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DriverError::Cancelled),
            result = OracleClient::connect(config.clone()) => match result {
                Ok(client) => client,
                Err(error) => {
                    return Err(match &relay {
                        Some(relay) => relay.explain(error),
                        None => error,
                    });
                }
            },
        };
        // A statement waiting on a lock fails as a lock, not as the
        // statement timeout that would otherwise report it.
        let lock_timeout = options.workspace_settings.lock_timeout.as_secs();
        if lock_timeout > 0 {
            let sql = format!("ALTER SESSION SET DDL_LOCK_TIMEOUT = {lock_timeout}");
            let _ = client
                .execute(&sql, None, 0, Some(Duration::from_secs(10)), &cancel)
                .await;
        }
        let server = version_info(&client.server_version);
        Ok(Arc::new(OracleConnection::new(
            client,
            config,
            relay,
            server,
            options.workspace_settings,
        )))
    }
}

/// The loopback address the helper dials in place of a forward, and
/// the relay that carries it over the transport.
fn relayed(transport: &Arc<dyn Transport>) -> Result<(String, u16, Option<Arc<Relay>>), DriverError> {
    let relay = Arc::new(Relay::start(transport.clone())?);
    Ok(("127.0.0.1".to_owned(), relay.port(), Some(relay)))
}

/// The service or SID, the role, and the bare username, read from the
/// database field and the username as the connect form holds them.
#[derive(Debug, PartialEq, Eq)]
struct ParsedConnectFields {
    service_name: String,
    sid: String,
    role: String,
    username: String,
}

fn parse_connect_fields(database: Option<&str>, username: &str) -> Result<ParsedConnectFields, DriverError> {
    let database = database.map(str::trim).filter(|database| !database.is_empty());
    let Some(database) = database else {
        return Err(DriverError::Config(ConfigError::DatabaseRequired));
    };
    let name = database;
    let mut role = "normal".to_owned();
    let (service_name, sid) = match strip_prefix_ci(name, "sid:") {
        Some(sid) => (String::new(), sid.trim().to_owned()),
        None => (name.to_owned(), String::new()),
    };
    if service_name.is_empty() && sid.is_empty() {
        return Err(DriverError::Config(ConfigError::DatabaseRequired));
    }
    // SQL*Plus spells the privilege after the username: sys as sysdba.
    let username = username.trim();
    let (username, username_role) = match strip_suffix_ci(username, " as sysdba") {
        Some(bare) => (bare.trim().to_owned(), Some("sysdba")),
        None => match strip_suffix_ci(username, " as sysoper") {
            Some(bare) => (bare.trim().to_owned(), Some("sysoper")),
            None => (username.to_owned(), None),
        },
    };
    if let Some(username_role) = username_role {
        role = username_role.to_owned();
    }
    Ok(ParsedConnectFields {
        service_name,
        sid,
        role,
        username,
    })
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &text[prefix.len()..])
}

fn strip_suffix_ci<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let start = text.len().checked_sub(suffix.len())?;
    text.get(start..)
        .filter(|tail| tail.eq_ignore_ascii_case(suffix))
        .map(|_| &text[..start])
}

/// `19.0.0.0.0`, or the banner the server reports, into a ServerInfo.
/// The first dotted number in the text is the release.
fn version_info(version: &str) -> ServerInfo {
    let release = version
        .split(|character: char| !(character.is_ascii_digit() || character == '.'))
        .find(|part| part.contains('.') && part.chars().next().is_some_and(|first| first.is_ascii_digit()))
        .unwrap_or("");
    let mut numbers = release.split('.').filter_map(|part| part.parse::<u32>().ok());
    let major = numbers.next().unwrap_or(0);
    let minor = numbers.next().unwrap_or(0);
    let patch = numbers.next().unwrap_or(0);
    let product = if version.to_ascii_uppercase().contains("EXPRESS") {
        "Oracle Database Express Edition"
    } else {
        "Oracle Database"
    };
    let info = ServerInfo::new(product, version, major, minor, patch);
    if release.is_empty() {
        info
    } else {
        info.with_release(release)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_metadata_matches_oracle() {
        assert_eq!(OracleDriver.id(), "oracle");
        assert_eq!(OracleDriver.display_name(), "Oracle");
        assert_eq!(OracleDriver.capabilities().default_port(), Some(1521));
        assert!(OracleDriver.capabilities().database_required);
        assert!(
            OracleDriver
                .capabilities()
                .object_kinds
                .contains(&ObjectKind::MaterializedView)
        );
        assert_eq!(OracleDriver.explain_variants().len(), 1);
    }

    #[test]
    fn database_field_is_a_service_name_by_default() {
        let parsed = parse_connect_fields(Some("ORCLPDB1"), "hr").unwrap();
        assert_eq!(parsed.service_name, "ORCLPDB1");
        assert_eq!(parsed.sid, "");
        assert_eq!(parsed.role, "normal");
        assert_eq!(parsed.username, "hr");
    }

    #[test]
    fn sid_prefix_is_read() {
        let parsed = parse_connect_fields(Some("sid:ORCL"), "sys").unwrap();
        assert_eq!(parsed.sid, "ORCL");
        assert_eq!(parsed.service_name, "");

        assert!(parse_connect_fields(None, "hr").is_err());
        assert!(parse_connect_fields(Some("sid:"), "hr").is_err());
    }

    #[test]
    fn username_may_carry_the_privilege() {
        let parsed = parse_connect_fields(Some("ORCL"), "sys as sysdba").unwrap();
        assert_eq!(parsed.username, "sys");
        assert_eq!(parsed.role, "sysdba");

        let parsed = parse_connect_fields(Some("ORCL"), "SYS AS SYSOPER").unwrap();
        assert_eq!(parsed.username, "SYS");
        assert_eq!(parsed.role, "sysoper");
    }

    #[test]
    fn version_info_reads_the_release() {
        let server = version_info("19.0.0.0.0");
        assert_eq!(server.major, 19);
        assert_eq!(server.release, "19.0.0.0.0");
        let server = version_info("Oracle Database 23ai Free Release 23.0.0.0.0");
        assert_eq!(server.major, 23);
    }
}
