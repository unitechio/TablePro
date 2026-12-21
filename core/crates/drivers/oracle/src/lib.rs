//! The Oracle driver: Oracle's own thin client, the `oracledb`
//! crate, in process on a worker thread per session, one session for
//! the workspace and one per editor tab. The crate is still in beta
//! and speaks to Oracle Database 12 and later; the OCI and OCI8
//! drivers, which need Oracle Instant Client, are refused by name. The database field of a connection is the service
//! name; a `sid:` prefix makes it a SID instead, and an `ora:v1:`
//! prefix carries the extended connection spec (base64url JSON, see
//! `ConnectionSpec`) the connection form writes for the other shapes:
//! TNS, a long descriptor, a JDBC-style URL, the thin/OCI driver
//! choice, read-only, a session time zone and a startup script. A
//! username ending in `as sysdba` or `as sysoper` asks for that
//! privilege. An SSH forward reaches the client through a loopback
//! relay, since the client dials TCP itself.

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
    DatabaseDriver, DriverCapabilities, DriverError, EndpointKind, EstimateQuality, NetworkTarget, ReadOnlyEnforcement,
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
    ObjectKind::Package,
    ObjectKind::PackageBody,
    ObjectKind::Type,
    ObjectKind::TypeBody,
    ObjectKind::Synonym,
    ObjectKind::DbLink,
];

static TLS_CAPABILITIES: TlsCapabilities = TlsCapabilities {
    modes: TLS_MODES,
    // A plain listener on 1521 is the usual Oracle setup; TCPS
    // listeners answer on 2484.
    default_mode: TlsMode::Disable,
    tls_ports: &[2484],
    // The CA path is read as an Oracle wallet folder holding
    // ewallet.pem, the one certificate store the thin client reads;
    // a client identity of its own is not accepted yet.
    ca_file: true,
    client_identity: false,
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
        // The client dials a TCP address itself. A plain endpoint is
        // dialled as it stands; an SSH forward, in-process on Windows
        // or a socket the system OpenSSH client listens on, is carried
        // by a loopback relay the client dials instead, kept for the
        // connection's whole life so every later session shares it. A
        // local socket server is not an Oracle endpoint, and is
        // refused rather than bypassed.
        let (host, port, relay) = match target.transport.route() {
            TransportRoute::Tcp(endpoint) => (endpoint.host().to_owned(), endpoint.port(), None),
            TransportRoute::InProcess => relayed(&target.transport)?,
            TransportRoute::UnixSocket(_) if target.transport.kind().class() == TransportClass::SshForward => {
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
        let mut parsed = parse_connect_fields(target.database.as_deref(), username)?;
        // A descriptor or URL names its own address. It wins over the
        // form's host and port on a direct route; through a relay the
        // forward's target is the address that matters, and the client
        // must keep dialling the relay, so the spec address and the
        // spec's whole connect string are left aside there, in favour
        // of the service or SID read out of them. A TNS alias names
        // neither, since it resolves to the real host and would walk
        // past the tunnel, so it is refused on a relayed route.
        let (host, port) = if relay.is_none() {
            (parsed.host.clone().unwrap_or(host), parsed.port.unwrap_or(port))
        } else {
            if parsed.service_name.is_empty() && parsed.sid.is_empty() {
                return Err(spec_error(
                    "a TNS alias cannot go through an SSH tunnel, since it resolves to the real host; use the Long format, whose descriptor names the service or SID".to_owned(),
                ));
            }
            parsed.connect_string.clear();
            (host, port)
        };
        // An empty host is this machine, as a JDBC URL with no host
        // spells it: oracle:thin:@:15211:portal1.
        let host = if host.trim().is_empty() {
            "localhost".to_owned()
        } else {
            host.trim().to_owned()
        };
        check_tls(&target, &parsed, &host)?;
        // The thin client runs in process, so a helper path in the
        // spec chooses nothing; it is kept in the spec for a later
        // OCI backend.
        let _ = &parsed.helper_path;
        // A read-only spec turns the client guard on for the whole
        // connection, whichever way the workspace itself was opened.
        let mut settings = options.workspace_settings;
        settings.read_only |= parsed.read_only;
        let (config, dialled) = build_config(
            &target,
            &parsed,
            host,
            port,
            password.expose_secret(),
            options.liveness.login_timeout,
            relay.is_some(),
        );
        let mut client = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(DriverError::Cancelled),
            result = OracleClient::connect(config.clone()) => match result {
                Ok(client) => client,
                Err(error) => {
                    let error = match &relay {
                        Some(relay) => relay.explain(error),
                        None => error,
                    };
                    return Err(with_dialled(error, &dialled));
                }
            },
        };
        // A statement waiting on a lock fails as a lock, not as the
        // statement timeout that would otherwise report it. A read-only
        // session runs no DDL, and the client has already opened its
        // read-only transaction, so the setting is skipped there.
        let lock_timeout = settings.lock_timeout.as_secs();
        if lock_timeout > 0 && !parsed.read_only {
            let sql = format!("ALTER SESSION SET DDL_LOCK_TIMEOUT = {lock_timeout}");
            let _ = client
                .execute(&sql, None, 0, Some(Duration::from_secs(10)), &cancel)
                .await;
        }
        let server = version_info(&client.server_version);
        Ok(Arc::new(OracleConnection::new(client, config, relay, server, settings)))
    }
}

/// The config one session connects with, and what was dialled, for a
/// connect error to carry: the effective host and port and whether a
/// SID or a service name was asked for, so it can be set beside
/// another client's working settings. Through a relay the dialled
/// address is loopback, so the forward's target is named too.
fn build_config(
    target: &NetworkTarget,
    parsed: &ParsedConnectFields,
    host: String,
    port: u16,
    password: &str,
    login_timeout: Duration,
    relayed: bool,
) -> (ConnectConfig, String) {
    let config = ConnectConfig {
        host,
        port,
        username: parsed.username.clone(),
        password: password.to_owned(),
        service_name: parsed.service_name.clone(),
        sid: parsed.sid.clone(),
        role: parsed.role.clone(),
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
        ca_certificate_path: target
            .tls
            .ca_file
            .as_ref()
            .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
        connect_timeout_seconds: login_timeout.as_secs_f64(),
        read_only: parsed.read_only,
        time_zone: parsed.time_zone.clone(),
        startup_script: parsed.startup_script.clone(),
        keep_alive_seconds: parsed.keep_alive_seconds,
        auto_disconnect_seconds: parsed.auto_disconnect_seconds,
        transaction_control: parsed.transaction_control.clone(),
        connect_string: parsed.connect_string.clone(),
    };
    let dialled = if relayed {
        let endpoint = target.transport.service_endpoint();
        format!(
            "{} through the SSH relay to {}:{}",
            config.describe(),
            endpoint.host(),
            endpoint.port()
        )
    } else {
        config.describe()
    };
    (config, dialled)
}

/// The thin client verifies TCPS against the public roots and an
/// Oracle wallet, and takes no CA file, client identity or server
/// name of its own yet. Those are refused by name rather than
/// silently dropped, which would connect with weaker checks than
/// the form asked for.
fn check_tls(target: &NetworkTarget, parsed: &ParsedConnectFields, host: &str) -> Result<(), DriverError> {
    if target.tls.client_identity.is_some() {
        return Err(spec_error(
            "a client certificate is not supported by the thin driver yet; an Oracle wallet folder as the CA path carries one".to_owned(),
        ));
    }
    if let Some(ca_file) = &target.tls.ca_file
        && !ca_file.join("ewallet.pem").is_file()
    {
        return Err(spec_error(
            "the CA path must be an Oracle wallet folder holding ewallet.pem; a CA file on its own is not read by the thin driver yet".to_owned(),
        ));
    }
    if target.tls.mode != TlsMode::Disable && parsed.connect_string.is_empty() && target.tls_server_name() != host {
        return Err(spec_error(
            "a TLS server name override is not supported by the thin driver yet".to_owned(),
        ));
    }
    Ok(())
}

/// The loopback address the client dials in place of a forward, and
/// the relay that carries it over the transport.
fn relayed(transport: &Arc<dyn Transport>) -> Result<(String, u16, Option<Arc<Relay>>), DriverError> {
    let relay = Arc::new(Relay::start(transport.clone())?);
    Ok(("127.0.0.1".to_owned(), relay.port(), Some(relay)))
}

/// The service or SID, the role, and the bare username, read from the
/// database field and the username as the connect form holds them,
/// with the extended spec's session options beside them.
#[derive(Debug, Default, PartialEq, Eq)]
struct ParsedConnectFields {
    service_name: String,
    sid: String,
    role: String,
    username: String,
    /// The address a descriptor or URL names, where it names one.
    host: Option<String>,
    port: Option<u16>,
    /// A connect string carried whole: a TNS alias, or a long
    /// descriptor. The service or SID read out of a descriptor stays
    /// beside it, for a relayed route and for the error message.
    connect_string: String,
    read_only: bool,
    time_zone: String,
    startup_script: String,
    // Parsed to keep the spec whole. The thin client runs in
    // process, so no helper binary is chosen; a later OCI backend
    // may read it.
    helper_path: String,
    keep_alive_seconds: u64,
    // Parsed and carried in the config, but nothing applies them yet:
    // the driver has no idle-disconnect timer, and transaction control
    // stays the editor session's own begin/commit either way. They are
    // kept so a spec written today round-trips when they land.
    auto_disconnect_seconds: u64,
    transaction_control: String,
}

/// The extended connection spec, stored in the database field as
/// `ora:v1:` plus base64url-without-padding JSON. Every field is
/// optional; `type` says which of them names the database. The plain
/// service name and the `sid:` prefix stay valid beside it, so a
/// connection saved before the spec existed still opens.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ConnectionSpec {
    #[serde(rename = "type")]
    kind: Option<String>,
    service_name: Option<String>,
    sid: Option<String>,
    tns_alias: Option<String>,
    descriptor: Option<String>,
    url: Option<String>,
    driver: Option<String>,
    // Only the OCI drivers read an Instant Client directory, and they
    // are refused below, so this is parsed to keep the spec whole and
    // otherwise left alone.
    #[serde(rename = "instantClientDir")]
    _instant_client_dir: Option<String>,
    helper_path: Option<String>,
    read_only: Option<bool>,
    transaction_control: Option<String>,
    keep_alive_seconds: Option<i64>,
    auto_disconnect_seconds: Option<i64>,
    time_zone: Option<String>,
    startup_script: Option<String>,
}

const SPEC_PREFIX: &str = "ora:v1:";

fn spec_error(message: String) -> DriverError {
    DriverError::Protocol(format!("Oracle connection spec: {message}"))
}

fn parse_connect_fields(database: Option<&str>, username: &str) -> Result<ParsedConnectFields, DriverError> {
    let database = database.map(str::trim).filter(|database| !database.is_empty());
    let Some(database) = database else {
        return Err(DriverError::Config(ConfigError::DatabaseRequired));
    };
    let mut parsed = match strip_prefix_ci(database, SPEC_PREFIX) {
        Some(encoded) => parse_spec(encoded)?,
        None => {
            let (service_name, sid) = match strip_prefix_ci(database, "sid:") {
                Some(sid) => (String::new(), sid.trim().to_owned()),
                None => (database.to_owned(), String::new()),
            };
            if service_name.is_empty() && sid.is_empty() {
                return Err(DriverError::Config(ConfigError::DatabaseRequired));
            }
            ParsedConnectFields {
                service_name,
                sid,
                ..ParsedConnectFields::default()
            }
        }
    };
    // SQL*Plus spells the privilege after the username: sys as sysdba.
    let username = username.trim();
    let (username, username_role) = match strip_suffix_ci(username, " as sysdba") {
        Some(bare) => (bare.trim().to_owned(), Some("sysdba")),
        None => match strip_suffix_ci(username, " as sysoper") {
            Some(bare) => (bare.trim().to_owned(), Some("sysoper")),
            None => (username.to_owned(), None),
        },
    };
    parsed.username = username;
    parsed.role = username_role.unwrap_or("normal").to_owned();
    Ok(parsed)
}

fn parse_spec(encoded: &str) -> Result<ParsedConnectFields, DriverError> {
    use base64::Engine;
    // The form writes no padding; tolerate it anyway, since a spec can
    // be pasted from a tool that pads.
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded.trim().trim_end_matches('='))
        .map_err(|error| spec_error(format!("the stored spec is not base64url ({error})")))?;
    let spec: ConnectionSpec = serde_json::from_slice(&bytes)
        .map_err(|error| spec_error(format!("the stored spec is not the expected JSON ({error})")))?;

    // The client is Oracle's thin driver. OCI and OCI8 need Oracle
    // Instant Client on the machine, which nothing here loads, so the
    // choice is refused by name instead of silently connecting thin.
    match spec.driver.as_deref().map(str::trim) {
        None | Some("") | Some("thin") => {}
        Some(driver @ ("oci" | "oci8")) => {
            return Err(spec_error(format!(
                "the {} driver is not supported yet, since it needs Oracle Instant Client; choose the Thin driver",
                driver.to_ascii_uppercase()
            )));
        }
        Some(driver) => return Err(spec_error(format!("unknown driver {driver:?}"))),
    }
    let transaction_control = spec
        .transaction_control
        .as_deref()
        .map(str::trim)
        .filter(|control| !control.is_empty())
        .unwrap_or("auto")
        .to_ascii_lowercase();
    if !matches!(transaction_control.as_str(), "auto" | "manual") {
        return Err(spec_error(format!(
            "unknown transaction control {transaction_control:?}"
        )));
    }
    let seconds = |value: Option<i64>, field: &str| -> Result<u64, DriverError> {
        match value {
            None => Ok(0),
            Some(value) if value >= 0 => Ok(u64::try_from(value).unwrap_or(0)),
            Some(_) => Err(spec_error(format!("{field} must not be negative"))),
        }
    };

    let mut parsed = ParsedConnectFields {
        read_only: spec.read_only.unwrap_or(false),
        time_zone: spec_text(&spec.time_zone).unwrap_or_default(),
        startup_script: spec.startup_script.clone().unwrap_or_default(),
        helper_path: spec_text(&spec.helper_path).unwrap_or_default(),
        keep_alive_seconds: seconds(spec.keep_alive_seconds, "keepAliveSeconds")?,
        auto_disconnect_seconds: seconds(spec.auto_disconnect_seconds, "autoDisconnectSeconds")?,
        transaction_control,
        ..ParsedConnectFields::default()
    };

    apply_spec_kind(&spec, &mut parsed)?;
    if parsed.service_name.is_empty() && parsed.sid.is_empty() && parsed.connect_string.is_empty() {
        return Err(DriverError::Config(ConfigError::DatabaseRequired));
    }
    Ok(parsed)
}

/// A connect error with what was dialled appended to its message, so
/// a refusal can be set beside another client's working settings.
/// The error keeps its kind; only the wording grows.
fn with_dialled(error: DriverError, dialled: &str) -> DriverError {
    let note = format!(" ({dialled})");
    match error {
        DriverError::Server(mut diagnostics) => {
            diagnostics.message.push_str(&note);
            DriverError::Server(diagnostics)
        }
        DriverError::LoginRefused(mut diagnostics) => {
            diagnostics.message.push_str(&note);
            DriverError::LoginRefused(diagnostics)
        }
        DriverError::Auth {
            diagnostics: Some(mut diagnostics),
        } => {
            diagnostics.message.push_str(&note);
            DriverError::Auth {
                diagnostics: Some(diagnostics),
            }
        }
        DriverError::Protocol(message) => DriverError::Protocol(format!("{message}{note}")),
        DriverError::Tls { failure, detail } => DriverError::Tls {
            failure,
            detail: format!("{detail}{note}"),
        },
        DriverError::ConnectionLost { .. } | DriverError::Timeout { .. } => {
            DriverError::Protocol(format!("the connection was refused or lost{note}"))
        }
        other => other,
    }
}

fn spec_text(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// Which database the spec names, by its type, or by whichever field
/// is filled where it carries no type.
fn apply_spec_kind(spec: &ConnectionSpec, parsed: &mut ParsedConnectFields) -> Result<(), DriverError> {
    let kind = spec
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|kind| !kind.is_empty())
        .map(str::to_ascii_lowercase);
    match kind.as_deref() {
        Some("service") => {
            parsed.service_name = spec_text(&spec.service_name)
                .ok_or_else(|| spec_error("a service connection needs a service name".to_owned()))?;
        }
        Some("sid") => {
            parsed.sid = spec_text(&spec.sid).ok_or_else(|| spec_error("a SID connection needs a SID".to_owned()))?;
        }
        Some("tns") => {
            // The client resolves the alias through tnsnames.ora,
            // found through TNS_ADMIN or ORACLE_HOME. A descriptor
            // beside the alias is carried whole instead, with the
            // service or SID read out of it.
            if let Some(descriptor) = spec_text(&spec.descriptor) {
                apply_descriptor(parsed, &descriptor)?;
                parsed.connect_string = descriptor;
            } else if let Some(alias) = spec_text(&spec.tns_alias) {
                parsed.connect_string = alias;
                parsed.service_name = spec_text(&spec.service_name).unwrap_or_default();
                parsed.sid = spec_text(&spec.sid).unwrap_or_default();
            } else if let Some(service_name) = spec_text(&spec.service_name) {
                parsed.service_name = service_name;
            } else if let Some(sid) = spec_text(&spec.sid) {
                parsed.sid = sid;
            } else {
                return Err(spec_error("a TNS connection needs an alias or a descriptor".to_owned()));
            }
        }
        Some("long") => {
            let descriptor = spec_text(&spec.descriptor)
                .ok_or_else(|| spec_error("a Long format connection needs a descriptor".to_owned()))?;
            apply_descriptor(parsed, &descriptor)?;
            parsed.connect_string = descriptor;
        }
        Some("url") => {
            let url = spec_text(&spec.url).ok_or_else(|| spec_error("a URL connection needs a URL".to_owned()))?;
            apply_url(parsed, &url)?;
        }
        Some(kind) => return Err(spec_error(format!("unknown connection type {kind:?}"))),
        // No type: take whichever field names the database.
        None => {
            if let Some(service_name) = spec_text(&spec.service_name) {
                parsed.service_name = service_name;
            } else if let Some(sid) = spec_text(&spec.sid) {
                parsed.sid = sid;
            } else if let Some(descriptor) = spec_text(&spec.descriptor) {
                apply_descriptor(parsed, &descriptor)?;
                parsed.connect_string = descriptor;
            } else if let Some(url) = spec_text(&spec.url) {
                apply_url(parsed, &url)?;
            } else if let Some(alias) = spec_text(&spec.tns_alias) {
                parsed.connect_string = alias;
            } else {
                return Err(DriverError::Config(ConfigError::DatabaseRequired));
            }
        }
    }
    Ok(())
}

/// Read host, port and service or SID out of a connect descriptor,
/// `(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=...)(PORT=...))`
/// `(CONNECT_DATA=(SERVICE_NAME=...)))`. The first address wins: an
/// address list's failover is more than one dial; the descriptor is
/// carried whole to the client, which walks the list itself. The protocol is left to the form's TLS setting.
fn apply_descriptor(parsed: &mut ParsedConnectFields, descriptor: &str) -> Result<(), DriverError> {
    parsed.host = descriptor_value(descriptor, "HOST");
    parsed.port = match descriptor_value(descriptor, "PORT") {
        Some(port) => Some(
            port.parse::<u16>()
                .ok()
                .filter(|port| *port > 0)
                .ok_or_else(|| spec_error(format!("the descriptor port {port:?} is not a port")))?,
        ),
        None => None,
    };
    if let Some(service_name) = descriptor_value(descriptor, "SERVICE_NAME") {
        parsed.service_name = service_name;
    } else if let Some(sid) = descriptor_value(descriptor, "SID") {
        parsed.sid = sid;
    } else {
        return Err(spec_error("the descriptor names no SERVICE_NAME or SID".to_owned()));
    }
    Ok(())
}

/// The value of `(KEY=value)` in a descriptor, matched without case.
/// The key must open a group, so `SID` never matches inside a longer
/// key, and the value runs to the closing parenthesis.
fn descriptor_value(descriptor: &str, key: &str) -> Option<String> {
    let upper = descriptor.to_ascii_uppercase();
    let mut search_from = 0;
    while let Some(found) = upper[search_from..].find(key) {
        let start = search_from + found;
        let before = descriptor[..start].trim_end().chars().next_back();
        let rest = descriptor[start + key.len()..].trim_start();
        if before == Some('(') {
            let Some(value) = rest.strip_prefix('=') else {
                search_from = start + key.len();
                continue;
            };
            let value = value.trim_start();
            let end = value.find([')', '(']).unwrap_or(value.len());
            let value = value[..end].trim();
            if !value.is_empty() {
                return Some(value.to_owned());
            }
            return None;
        }
        search_from = start + key.len();
    }
    None
}

/// Read host, port and service or SID out of the URL shapes the form
/// accepts: `oracle:thin:@//host:port/service`,
/// `oracle:thin:@host:port:sid`, a descriptor after the `@`, and the
/// same without the JDBC prefix. Credentials in the URL are left
/// aside; the form's username and password are the ones that log in.
fn apply_url(parsed: &mut ParsedConnectFields, url: &str) -> Result<(), DriverError> {
    let mut rest = url.trim();
    if let Some(after) = strip_prefix_ci(rest, "jdbc:") {
        rest = after;
    }
    if let Some(after) = strip_prefix_ci(rest, "oracle:") {
        rest = after;
        // oracle:thin:@... and oracle:oci:@... spell the driver in
        // the URL; the spec's own driver field already decided it.
        for driver in ["thin:", "oci8:", "oci:"] {
            if let Some(after) = strip_prefix_ci(rest, driver) {
                rest = after;
                break;
            }
        }
        rest = rest.strip_prefix('@').unwrap_or(rest);
    }
    if rest.starts_with('(') {
        apply_descriptor(parsed, rest)?;
        parsed.connect_string = rest.to_owned();
        return Ok(());
    }
    let authority = rest.strip_prefix("//").unwrap_or(rest);
    // Userinfo, where present, ends at the last @ before the path.
    let authority = match authority.rfind('@') {
        Some(at) if !authority[..at].contains('/') => &authority[at + 1..],
        _ => authority,
    };
    let (host_port, service) = match authority.split_once('/') {
        Some((host_port, service)) => (host_port, Some(service.trim())),
        None => (authority, None),
    };
    // host:port:sid is the old JDBC shape; the SID follows the port. A
    // bracketed IPv6 literal keeps its own colons.
    let (host, port, sid) = if let Some(rest) = host_port.strip_prefix('[') {
        match rest.split_once(']') {
            Some((host, after)) => {
                let mut parts = after.trim_start_matches(':').splitn(2, ':');
                let port = parts.next().filter(|port| !port.is_empty());
                (host, port, parts.next())
            }
            None => (host_port, None, None),
        }
    } else {
        let mut parts = host_port.rsplitn(3, ':');
        let last = parts.next().unwrap_or_default();
        match (parts.next(), parts.next()) {
            (Some(port), Some(host)) => (host, Some(port), Some(last)),
            (Some(host), None) => (host, Some(last), None),
            _ => (host_port, None, None),
        }
    };
    // An empty host is this machine, as JDBC spells it:
    // oracle:thin:@:15211:portal1.
    let host = host.trim();
    parsed.host = Some(if host.is_empty() {
        "localhost".to_owned()
    } else {
        host.to_owned()
    });
    parsed.port = match port {
        Some(port) => Some(
            port.trim()
                .parse::<u16>()
                .ok()
                .filter(|port| *port > 0)
                .ok_or_else(|| spec_error(format!("the URL port {port:?} is not a port")))?,
        ),
        None => None,
    };
    match (service.filter(|service| !service.is_empty()), sid) {
        (Some(service), _) => parsed.service_name = service.to_owned(),
        (None, Some(sid)) if !sid.trim().is_empty() => parsed.sid = sid.trim().to_owned(),
        _ => {
            return Err(spec_error(format!("the URL {url:?} names no service name or SID")));
        }
    }
    Ok(())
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

    fn spec_database(json: &str) -> String {
        use base64::Engine;
        format!(
            "ora:v1:{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
        )
    }

    #[test]
    fn spec_service_carries_the_session_options() {
        let database = spec_database(
            r#"{"type":"service","serviceName":"ORCLPDB1","driver":"thin","readOnly":true,
                "transactionControl":"manual","keepAliveSeconds":30,"autoDisconnectSeconds":600,
                "timeZone":"Asia/Bangkok","startupScript":"ALTER SESSION SET NLS_DATE_FORMAT='YYYY-MM-DD'",
                "helperPath":"C:\\tools\\helper.exe"}"#,
        );
        let parsed = parse_connect_fields(Some(&database), "hr").unwrap();
        assert_eq!(parsed.service_name, "ORCLPDB1");
        assert_eq!(parsed.sid, "");
        assert!(parsed.read_only);
        assert_eq!(parsed.transaction_control, "manual");
        assert_eq!(parsed.keep_alive_seconds, 30);
        assert_eq!(parsed.auto_disconnect_seconds, 600);
        assert_eq!(parsed.time_zone, "Asia/Bangkok");
        assert!(parsed.startup_script.contains("NLS_DATE_FORMAT"));
        assert_eq!(parsed.helper_path, r"C:\tools\helper.exe");
        assert_eq!(parsed.host, None);
    }

    #[test]
    fn spec_sid_and_untyped_fields_are_read() {
        let parsed = parse_connect_fields(Some(&spec_database(r#"{"type":"sid","sid":"XE"}"#)), "hr").unwrap();
        assert_eq!(parsed.sid, "XE");
        assert_eq!(parsed.service_name, "");
        assert_eq!(parsed.transaction_control, "auto");

        let parsed = parse_connect_fields(Some(&spec_database(r#"{"serviceName":"ORCL"}"#)), "hr").unwrap();
        assert_eq!(parsed.service_name, "ORCL");

        assert!(parse_connect_fields(Some(&spec_database(r#"{"type":"sid"}"#)), "hr").is_err());
        assert!(parse_connect_fields(Some(&spec_database(r#"{}"#)), "hr").is_err());
    }

    #[test]
    fn spec_long_descriptor_names_address_and_service() {
        let database = spec_database(
            r#"{"type":"long","descriptor":"(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=db.example)(PORT=1522))(CONNECT_DATA=(SERVICE_NAME=orclpdb)))"}"#,
        );
        let parsed = parse_connect_fields(Some(&database), "hr").unwrap();
        assert_eq!(parsed.host.as_deref(), Some("db.example"));
        assert_eq!(parsed.port, Some(1522));
        assert_eq!(parsed.service_name, "orclpdb");

        let database = spec_database(
            r#"{"type":"long","descriptor":"(description=(address=(host = 10.0.0.5)(port = 1521))(connect_data=(sid=XE)))"}"#,
        );
        let parsed = parse_connect_fields(Some(&database), "hr").unwrap();
        assert_eq!(parsed.host.as_deref(), Some("10.0.0.5"));
        assert_eq!(parsed.sid, "XE");

        let database = spec_database(r#"{"type":"long","descriptor":"(DESCRIPTION=(ADDRESS=(HOST=db.example)))"}"#);
        assert!(parse_connect_fields(Some(&database), "hr").is_err());
    }

    #[test]
    fn spec_tns_alias_is_carried_for_tnsnames_lookup() {
        let database = spec_database(r#"{"type":"tns","tnsAlias":"ORCLPDB"}"#);
        let parsed = parse_connect_fields(Some(&database), "hr").unwrap();
        assert_eq!(parsed.connect_string, "ORCLPDB");
        assert_eq!(parsed.service_name, "");
        assert_eq!(parsed.sid, "");

        let database = spec_database(
            r#"{"type":"tns","tnsAlias":"ORCLPDB","descriptor":"(DESCRIPTION=(ADDRESS=(HOST=db.example)(PORT=1521))(CONNECT_DATA=(SERVICE_NAME=orclpdb)))"}"#,
        );
        let parsed = parse_connect_fields(Some(&database), "hr").unwrap();
        assert_eq!(parsed.service_name, "orclpdb");
        assert_eq!(parsed.host.as_deref(), Some("db.example"));
        assert!(parsed.connect_string.contains("SERVICE_NAME=orclpdb"));

        assert!(parse_connect_fields(Some(&spec_database(r#"{"type":"tns"}"#)), "hr").is_err());
    }

    #[test]
    fn spec_url_with_no_host_is_localhost() {
        let parsed = parse_connect_fields(
            Some(&spec_database(
                r#"{"type":"url","url":"jdbc:oracle:thin:@:15211:portal1"}"#,
            )),
            "hr",
        )
        .unwrap();
        assert_eq!(parsed.host.as_deref(), Some("localhost"));
        assert_eq!(parsed.port, Some(15211));
        assert_eq!(parsed.sid, "portal1");
    }

    #[test]
    fn spec_url_shapes_are_read() {
        let parsed = parse_connect_fields(
            Some(&spec_database(
                r#"{"type":"url","url":"oracle:thin:@//db.example:1522/orclpdb"}"#,
            )),
            "hr",
        )
        .unwrap();
        assert_eq!(parsed.host.as_deref(), Some("db.example"));
        assert_eq!(parsed.port, Some(1522));
        assert_eq!(parsed.service_name, "orclpdb");

        let parsed = parse_connect_fields(
            Some(&spec_database(
                r#"{"type":"url","url":"oracle:thin:@db.example:1521:XE"}"#,
            )),
            "hr",
        )
        .unwrap();
        assert_eq!(parsed.sid, "XE");
        assert_eq!(parsed.port, Some(1521));

        let parsed = parse_connect_fields(
            Some(&spec_database(r#"{"type":"url","url":"oracle://db.example/orclpdb"}"#)),
            "hr",
        )
        .unwrap();
        assert_eq!(parsed.host.as_deref(), Some("db.example"));
        assert_eq!(parsed.port, None);
        assert_eq!(parsed.service_name, "orclpdb");

        let database = spec_database(r#"{"type":"url","url":"oracle:thin:@//db.example:1521"}"#);
        assert!(parse_connect_fields(Some(&database), "hr").is_err());
    }

    #[test]
    fn spec_oci_drivers_are_refused_by_name() {
        for driver in ["oci", "oci8"] {
            let database = spec_database(&format!(
                r#"{{"type":"service","serviceName":"ORCL","driver":"{driver}","instantClientDir":"C:\\instantclient"}}"#
            ));
            let error = parse_connect_fields(Some(&database), "hr").unwrap_err();
            assert!(error.to_string().contains("Instant Client"), "{error}");
            assert!(error.to_string().contains("Thin"), "{error}");
        }
        let database = spec_database(r#"{"type":"service","serviceName":"ORCL","driver":"jdbc"}"#);
        assert!(parse_connect_fields(Some(&database), "hr").is_err());
    }

    #[test]
    fn a_broken_spec_is_an_error_not_a_service_name() {
        assert!(parse_connect_fields(Some("ora:v1:not!base64"), "hr").is_err());
        assert!(parse_connect_fields(Some(&spec_database("not json")), "hr").is_err());
        assert!(parse_connect_fields(Some(&spec_database(r#"{"type":"wallet"}"#)), "hr").is_err());
        assert!(
            parse_connect_fields(
                Some(&spec_database(
                    r#"{"type":"service","serviceName":"ORCL","keepAliveSeconds":-5}"#
                )),
                "hr"
            )
            .is_err()
        );
        assert!(
            parse_connect_fields(
                Some(&spec_database(
                    r#"{"type":"service","serviceName":"ORCL","transactionControl":"sometimes"}"#
                )),
                "hr"
            )
            .is_err()
        );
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
