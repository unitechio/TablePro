using System.Globalization;
using System.Text;
using System.Text.Json;

namespace TablePro.App.Model;

// How an Oracle connection names its database, as DataGrip's connection type selector does.
public enum OracleConnectionType
{
    Sid,
    Service,
    Tns,
    LongForm,
    Url,
}

public enum OracleDriver
{
    Thin,
    Oci,
    Oci8,
}

public enum OracleTransactionControl
{
    Auto,
    Manual,
}

// What a pasted Oracle URL names; the host and port live on the connection, not in the spec.
public sealed record OracleUrlParts(
    string? UserName,
    string? Password,
    string Host,
    int? Port,
    OracleConnectionType Type,
    string? ServiceName = null,
    string? Sid = null,
    string? TnsAlias = null,
    string? Descriptor = null,
    OracleDriver? Driver = null);

// The address a TNS descriptor names, read out of a Long or TNS connect descriptor.
public sealed record OracleDescriptorParts(string? Host, int? Port, string? ServiceName, string? Sid);

// An Oracle connection's own settings, kept in the saved connection's database field so no storage
// change is needed: a plain service name stays plain, a plain SID stays "sid:XE", and anything
// richer is "ora:v1:" plus base64url JSON with camelCase fields, every one of them optional.
public sealed record OracleConnectionSpec
{
    public const string Prefix = "ora:v1:";
    public const string SidPrefix = "sid:";
    public const int DefaultPort = 1521;

    public OracleConnectionType Type { get; init; } = OracleConnectionType.Service;

    public string? ServiceName { get; init; }

    public string? Sid { get; init; }

    public string? TnsAlias { get; init; }

    public string? Descriptor { get; init; }

    public string? Url { get; init; }

    public OracleDriver Driver { get; init; } = OracleDriver.Thin;

    public string? InstantClientDir { get; init; }

    public string? HelperPath { get; init; }

    public bool? ReadOnly { get; init; }

    public OracleTransactionControl? TransactionControl { get; init; }

    public int? KeepAliveSeconds { get; init; }

    public int? AutoDisconnectSeconds { get; init; }

    public string? TimeZone { get; init; }

    public string? StartupScript { get; init; }

    // True when nothing beyond the type's own name is set, so the legacy plain forms can hold it.
    public bool IsPure =>
        Driver == OracleDriver.Thin
        && Blank(InstantClientDir) is null
        && Blank(HelperPath) is null
        && ReadOnly is not true
        && TransactionControl is not OracleTransactionControl.Auto
        && KeepAliveSeconds is null or 0
        && AutoDisconnectSeconds is null or 0
        && Blank(TimeZone) is null
        && Blank(StartupScript) is null
        && Type switch
        {
            OracleConnectionType.Service =>
                Blank(Sid) is null && Blank(TnsAlias) is null && Blank(Descriptor) is null && Blank(Url) is null,
            OracleConnectionType.Sid =>
                Blank(ServiceName) is null && Blank(TnsAlias) is null && Blank(Descriptor) is null && Blank(Url) is null,
            _ => false,
        };

    public static OracleConnectionSpec Parse(string? databaseField)
    {
        var field = databaseField?.Trim() ?? string.Empty;
        if (field.Length == 0)
        {
            return new OracleConnectionSpec();
        }

        if (field.StartsWith(Prefix, StringComparison.OrdinalIgnoreCase))
        {
            // A spec this build cannot read stays visible as a URL the form refuses, never as a service name.
            return TryDecode(field[Prefix.Length..], out var spec)
                ? spec
                : new OracleConnectionSpec { Type = OracleConnectionType.Url, Url = field };
        }

        if (field.StartsWith(SidPrefix, StringComparison.OrdinalIgnoreCase))
        {
            return new OracleConnectionSpec { Type = OracleConnectionType.Sid, Sid = field[SidPrefix.Length..].Trim() };
        }

        return new OracleConnectionSpec { Type = OracleConnectionType.Service, ServiceName = field };
    }

    public string ToDatabaseField()
    {
        if (IsPure && Type == OracleConnectionType.Service)
        {
            return Blank(ServiceName) ?? string.Empty;
        }

        if (IsPure && Type == OracleConnectionType.Sid)
        {
            return SidPrefix + (Blank(Sid) ?? string.Empty);
        }

        return Prefix + Encode(WriteJson());
    }

    // The JDBC-style URL DataGrip shows under the fields, built from what the form holds now.
    public string BuildUrl(string? host, int? port)
    {
        var driver = Driver switch
        {
            OracleDriver.Oci => "oci",
            OracleDriver.Oci8 => "oci8",
            _ => "thin",
        };
        // An empty host stays empty, as DataGrip writes it; it means this computer when connecting.
        var address = host?.Trim() ?? "localhost";
        var number = (port is > 0 ? port.Value : DefaultPort).ToString(CultureInfo.InvariantCulture);
        return Type switch
        {
            OracleConnectionType.Sid => $"jdbc:oracle:{driver}:@{address}:{number}:{Blank(Sid)}",
            OracleConnectionType.Tns => $"jdbc:oracle:{driver}:@{Blank(TnsAlias)}",
            OracleConnectionType.LongForm => $"jdbc:oracle:{driver}:@{Blank(Descriptor)}",
            OracleConnectionType.Url => Blank(Url) ?? string.Empty,
            _ => $"jdbc:oracle:{driver}:@//{address}:{number}/{Blank(ServiceName)}",
        };
    }

    // This spec with what a pasted URL names, keeping the driver and options the form already holds.
    public OracleConnectionSpec WithUrl(OracleUrlParts parts)
    {
        ArgumentNullException.ThrowIfNull(parts);
        return this with
        {
            Type = parts.Type,
            ServiceName = parts.ServiceName,
            Sid = parts.Sid,
            TnsAlias = parts.TnsAlias,
            Descriptor = parts.Descriptor,
            Url = null,
            Driver = parts.Driver ?? Driver,
        };
    }

    // Reads jdbc:oracle:thin:@host:port:SID, @//host:port/service, an @alias or @(DESCRIPTION=...)
    // target, oracle://user:pass@host:port/service (or ?sid=XE), //host:port/service and sid:XE.
    public static bool TryParseUrl(string? text, out OracleUrlParts parts)
    {
        parts = new OracleUrlParts(null, null, string.Empty, null, OracleConnectionType.Service);
        var url = text?.Trim() ?? string.Empty;
        if (url.Length == 0)
        {
            return false;
        }

        if (url.StartsWith(SidPrefix, StringComparison.OrdinalIgnoreCase))
        {
            var sid = url[SidPrefix.Length..].Trim();
            if (sid.Length == 0 || sid.Contains('/') || sid.Contains(':'))
            {
                return false;
            }

            parts = parts with { Type = OracleConnectionType.Sid, Sid = sid };
            return true;
        }

        if (url.StartsWith("jdbc:oracle:", StringComparison.OrdinalIgnoreCase))
        {
            return TryParseJdbc(url["jdbc:oracle:".Length..], out parts);
        }

        if (url.StartsWith("oracle://", StringComparison.OrdinalIgnoreCase))
        {
            return TryParseOracleUri(url, out parts);
        }

        if (url.StartsWith("//", StringComparison.Ordinal))
        {
            return TryParseTarget(url, null, null, null, out parts);
        }

        return false;
    }

    // The HOST, PORT, SERVICE_NAME and SID a connect descriptor names; false when the text is not
    // a balanced descriptor naming at least a host, a service or a SID.
    public static bool TryParseDescriptor(string? text, out OracleDescriptorParts parts)
    {
        parts = new OracleDescriptorParts(null, null, null, null);
        var descriptor = text?.Trim() ?? string.Empty;
        if (!descriptor.StartsWith('(') || !Balanced(descriptor))
        {
            return false;
        }

        string? host = null;
        string? service = null;
        string? sid = null;
        int? port = null;
        var index = 0;
        while (index < descriptor.Length)
        {
            var equals = descriptor.IndexOf('=', index);
            if (equals < 0)
            {
                break;
            }

            var key = KeyBefore(descriptor, equals);
            var value = ValueAfter(descriptor, equals + 1, out var next);
            index = Math.Max(next, equals + 1);
            if (value is null)
            {
                continue;
            }

            switch (key)
            {
                case "HOST":
                    host ??= value;
                    break;
                case "PORT":
                    if (port is null
                        && int.TryParse(value, NumberStyles.None, CultureInfo.InvariantCulture, out var number)
                        && number is > 0 and <= 65_535)
                    {
                        port = number;
                    }

                    break;
                case "SERVICE_NAME":
                    service ??= value;
                    break;
                case "SID":
                    sid ??= value;
                    break;
                default:
                    break;
            }
        }

        parts = new OracleDescriptorParts(host, port, service, sid);
        return host is not null || service is not null || sid is not null;
    }

    // Every alias a tnsnames.ora file names, with the descriptor each one stands for.
    public static IReadOnlyDictionary<string, string> ParseTnsNames(string? text)
    {
        var aliases = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        var body = StripComments(text ?? string.Empty);
        var index = 0;
        while (index < body.Length)
        {
            while (index < body.Length && char.IsWhiteSpace(body[index]))
            {
                index++;
            }

            if (index >= body.Length)
            {
                break;
            }

            var equals = body.IndexOf('=', index);
            if (equals < 0)
            {
                break;
            }

            var names = body[index..equals];
            index = equals + 1;
            while (index < body.Length && char.IsWhiteSpace(body[index]))
            {
                index++;
            }

            string value;
            if (index < body.Length && body[index] == '(')
            {
                var end = BalancedEnd(body, index);
                if (end < 0)
                {
                    break;
                }

                value = body[index..end].Trim();
                index = end;
            }
            else
            {
                var end = body.IndexOf('\n', index);
                end = end < 0 ? body.Length : end;
                value = body[index..end].Trim();
                index = end;
            }

            foreach (var name in names.Split(','))
            {
                var alias = name.Trim();
                // IFILE and friends point at another file; they name no database to pick.
                if (alias.Length > 0
                    && alias.All(character => char.IsLetterOrDigit(character) || character is '_' or '.' or '-')
                    && !alias.Equals("IFILE", StringComparison.OrdinalIgnoreCase)
                    && value.Length > 0)
                {
                    aliases.TryAdd(alias, value);
                }
            }
        }

        return aliases;
    }

    private static bool TryParseJdbc(string rest, out OracleUrlParts parts)
    {
        parts = new OracleUrlParts(null, null, string.Empty, null, OracleConnectionType.Service);
        var colon = rest.IndexOf(':');
        if (colon <= 0)
        {
            return false;
        }

        OracleDriver? driver = rest[..colon].ToLowerInvariant() switch
        {
            "thin" => OracleDriver.Thin,
            "oci" => OracleDriver.Oci,
            "oci8" => OracleDriver.Oci8,
            _ => null,
        };
        if (driver is null)
        {
            return false;
        }

        var body = rest[(colon + 1)..];
        string? user = null;
        string? password = null;
        string target;
        if (body.StartsWith('@'))
        {
            target = body[1..];
        }
        else
        {
            var at = body.IndexOf('@');
            if (at <= 0)
            {
                return false;
            }

            var credentials = body[..at];
            var slash = credentials.IndexOf('/');
            user = slash < 0 ? credentials : credentials[..slash];
            password = slash < 0 ? null : credentials[(slash + 1)..];
            target = body[(at + 1)..];
        }

        return TryParseTarget(target.Trim(), Blank(user), password, driver, out parts);
    }

    private static bool TryParseOracleUri(string url, out OracleUrlParts parts)
    {
        parts = new OracleUrlParts(null, null, string.Empty, null, OracleConnectionType.Service);
        // An empty host means this computer, as in oracle://:1521/shop.
        var addressed = url.Replace("oracle://:", "oracle://localhost:", StringComparison.OrdinalIgnoreCase)
            .Replace("@:", "@localhost:", StringComparison.Ordinal);
        if (!Uri.TryCreate(addressed, UriKind.Absolute, out var uri) || uri.Host.Length == 0)
        {
            return false;
        }

        string? user = null;
        string? password = null;
        if (uri.UserInfo.Length > 0)
        {
            var colon = uri.UserInfo.IndexOf(':');
            user = Uri.UnescapeDataString(colon < 0 ? uri.UserInfo : uri.UserInfo[..colon]);
            password = colon < 0 ? null : Uri.UnescapeDataString(uri.UserInfo[(colon + 1)..]);
        }

        var service = Uri.UnescapeDataString(uri.AbsolutePath.Trim('/'));
        string? sid = null;
        foreach (var pair in uri.Query.TrimStart('?').Split('&', StringSplitOptions.RemoveEmptyEntries))
        {
            var equals = pair.IndexOf('=');
            if (equals <= 0)
            {
                continue;
            }

            var key = pair[..equals];
            var value = Uri.UnescapeDataString(pair[(equals + 1)..]);
            if (key.Equals("sid", StringComparison.OrdinalIgnoreCase))
            {
                sid = value;
            }
            else if (key.Equals("service_name", StringComparison.OrdinalIgnoreCase)
                || key.Equals("serviceName", StringComparison.OrdinalIgnoreCase))
            {
                service = value;
            }
        }

        int? port = uri.Port > 0 ? uri.Port : null;
        if (Blank(sid) is { } named)
        {
            parts = new OracleUrlParts(Blank(user), password, uri.Host, port, OracleConnectionType.Sid, Sid: named);
            return true;
        }

        if (service.Length == 0)
        {
            return false;
        }

        parts = new OracleUrlParts(
            Blank(user), password, uri.Host, port, OracleConnectionType.Service, ServiceName: service);
        return true;
    }

    private static bool TryParseTarget(
        string target, string? user, string? password, OracleDriver? driver, out OracleUrlParts parts)
    {
        parts = new OracleUrlParts(user, password, string.Empty, null, OracleConnectionType.Service, Driver: driver);
        if (target.Length == 0)
        {
            return false;
        }

        if (target.StartsWith('('))
        {
            if (!TryParseDescriptor(target, out var descriptor))
            {
                return false;
            }

            parts = parts with
            {
                Host = descriptor.Host ?? string.Empty,
                Port = descriptor.Port,
                Type = OracleConnectionType.LongForm,
                Descriptor = target,
                ServiceName = descriptor.ServiceName,
                Sid = descriptor.Sid,
            };
            return true;
        }

        if (target.StartsWith("//", StringComparison.Ordinal))
        {
            var rest = target[2..];
            var slash = rest.IndexOf('/');
            if (slash <= 0 || slash == rest.Length - 1)
            {
                return false;
            }

            if (!TrySplitHostPort(rest[..slash], out var host, out var port))
            {
                return false;
            }

            parts = parts with
            {
                Host = host,
                Port = port,
                Type = OracleConnectionType.Service,
                ServiceName = Uri.UnescapeDataString(rest[(slash + 1)..]),
            };
            return true;
        }

        var lastColon = target.LastIndexOf(':');
        if (lastColon < 0)
        {
            // A bare name after the @ is a TNS alias, as the JDBC driver reads it.
            if (target.Contains('/') || target.Any(char.IsWhiteSpace))
            {
                return false;
            }

            parts = parts with { Type = OracleConnectionType.Tns, TnsAlias = target };
            return true;
        }

        var tail = target[(lastColon + 1)..];
        var slashAt = target.IndexOf('/');
        if (slashAt > 0 && slashAt < target.Length - 1)
        {
            // host:port/service without the //, Oracle's easy connect form.
            if (!TrySplitHostPort(target[..slashAt], out var host, out var port))
            {
                return false;
            }

            parts = parts with
            {
                Host = host,
                Port = port,
                Type = OracleConnectionType.Service,
                ServiceName = Uri.UnescapeDataString(target[(slashAt + 1)..]),
            };
            return true;
        }

        // host:port:SID, the oldest JDBC form.
        if (tail.Length == 0 || !TrySplitHostPort(target[..lastColon], out var sidHost, out var sidPort) || sidPort is null)
        {
            return false;
        }

        parts = parts with { Host = sidHost, Port = sidPort, Type = OracleConnectionType.Sid, Sid = tail };
        return true;
    }

    private static bool TrySplitHostPort(string text, out string host, out int? port)
    {
        host = string.Empty;
        port = null;
        var value = text.Trim();
        if (value.StartsWith('['))
        {
            var close = value.IndexOf(']');
            if (close <= 1)
            {
                return false;
            }

            host = value[1..close];
            var rest = value[(close + 1)..];
            return rest.Length == 0 || (rest.StartsWith(':') && TryPort(rest[1..], out port));
        }

        var colon = value.LastIndexOf(':');
        if (colon < 0)
        {
            host = value;
            return host.Length > 0 && !host.Contains('/');
        }

        // ":15211" names this computer, the way DataGrip leaves the host empty.
        host = colon == 0 ? "localhost" : value[..colon];
        return TryPort(value[(colon + 1)..], out port);
    }

    private static bool TryPort(string text, out int? port)
    {
        port = null;
        if (!int.TryParse(text.Trim(), NumberStyles.None, CultureInfo.InvariantCulture, out var number)
            || number is < 1 or > 65_535)
        {
            return false;
        }

        port = number;
        return true;
    }

    private static bool Balanced(string text) => BalancedEnd(text, 0) == text.Length;

    // The index just past the bracket that closes the one at start, or -1 when it never closes.
    private static int BalancedEnd(string text, int start)
    {
        var depth = 0;
        for (var index = start; index < text.Length; index++)
        {
            if (text[index] == '(')
            {
                depth++;
            }
            else if (text[index] == ')' && --depth == 0)
            {
                return index + 1;
            }
        }

        return -1;
    }

    private static string KeyBefore(string text, int equals)
    {
        var end = equals;
        while (end > 0 && char.IsWhiteSpace(text[end - 1]))
        {
            end--;
        }

        var start = end;
        while (start > 0 && (char.IsLetterOrDigit(text[start - 1]) || text[start - 1] == '_'))
        {
            start--;
        }

        return text[start..end].ToUpperInvariant();
    }

    // A leaf value after an =, or null when the value is a nested group the scan walks into instead.
    private static string? ValueAfter(string text, int start, out int next)
    {
        var index = start;
        while (index < text.Length && char.IsWhiteSpace(text[index]))
        {
            index++;
        }

        next = index;
        if (index >= text.Length || text[index] == '(')
        {
            return null;
        }

        var end = index;
        while (end < text.Length && text[end] != ')')
        {
            end++;
        }

        next = end;
        var value = text[index..end].Trim().Trim('"');
        return value.Length == 0 ? null : value;
    }

    private static string StripComments(string text)
    {
        var lines = text.Split('\n');
        for (var index = 0; index < lines.Length; index++)
        {
            var hash = lines[index].IndexOf('#');
            if (hash >= 0)
            {
                lines[index] = lines[index][..hash];
            }
        }

        return string.Join('\n', lines);
    }

    private byte[] WriteJson()
    {
        using var stream = new MemoryStream();
        using (var writer = new Utf8JsonWriter(stream))
        {
            writer.WriteStartObject();
            writer.WriteString("type", Type switch
            {
                OracleConnectionType.Sid => "sid",
                OracleConnectionType.Tns => "tns",
                OracleConnectionType.LongForm => "long",
                OracleConnectionType.Url => "url",
                _ => "service",
            });
            WriteText(writer, "serviceName", ServiceName);
            WriteText(writer, "sid", Sid);
            WriteText(writer, "tnsAlias", TnsAlias);
            WriteText(writer, "descriptor", Descriptor);
            WriteText(writer, "url", Url);
            if (Driver != OracleDriver.Thin)
            {
                writer.WriteString("driver", Driver == OracleDriver.Oci ? "oci" : "oci8");
            }

            WriteText(writer, "instantClientDir", InstantClientDir);
            WriteText(writer, "helperPath", HelperPath);
            if (ReadOnly is true)
            {
                writer.WriteBoolean("readOnly", true);
            }

            // Manual is the driver's default, so only Auto is written.
            if (TransactionControl is OracleTransactionControl.Auto)
            {
                writer.WriteString("transactionControl", "auto");
            }

            if (KeepAliveSeconds is > 0)
            {
                writer.WriteNumber("keepAliveSeconds", KeepAliveSeconds.Value);
            }

            if (AutoDisconnectSeconds is > 0)
            {
                writer.WriteNumber("autoDisconnectSeconds", AutoDisconnectSeconds.Value);
            }

            WriteText(writer, "timeZone", TimeZone);
            WriteText(writer, "startupScript", StartupScript);
            writer.WriteEndObject();
        }

        return stream.ToArray();
    }

    private static void WriteText(Utf8JsonWriter writer, string name, string? value)
    {
        if (Blank(value) is { } text)
        {
            writer.WriteString(name, text);
        }
    }

    private static bool TryDecode(string encoded, out OracleConnectionSpec spec)
    {
        spec = new OracleConnectionSpec();
        try
        {
            var padded = encoded.Replace('-', '+').Replace('_', '/');
            padded = padded.PadRight(padded.Length + ((4 - (padded.Length % 4)) % 4), '=');
            var json = Convert.FromBase64String(padded);
            using var document = JsonDocument.Parse(json);
            if (document.RootElement.ValueKind != JsonValueKind.Object)
            {
                return false;
            }

            var root = document.RootElement;
            spec = new OracleConnectionSpec
            {
                Type = Text(root, "type") switch
                {
                    "sid" => OracleConnectionType.Sid,
                    "tns" => OracleConnectionType.Tns,
                    "long" => OracleConnectionType.LongForm,
                    "url" => OracleConnectionType.Url,
                    _ => OracleConnectionType.Service,
                },
                ServiceName = Text(root, "serviceName"),
                Sid = Text(root, "sid"),
                TnsAlias = Text(root, "tnsAlias"),
                Descriptor = Text(root, "descriptor"),
                Url = Text(root, "url"),
                Driver = Text(root, "driver") switch
                {
                    "oci" => OracleDriver.Oci,
                    "oci8" => OracleDriver.Oci8,
                    _ => OracleDriver.Thin,
                },
                InstantClientDir = Text(root, "instantClientDir"),
                HelperPath = Text(root, "helperPath"),
                ReadOnly = root.TryGetProperty("readOnly", out var readOnly)
                    && readOnly.ValueKind is JsonValueKind.True or JsonValueKind.False
                        ? readOnly.GetBoolean()
                        : null,
                TransactionControl = Text(root, "transactionControl") switch
                {
                    "manual" => OracleTransactionControl.Manual,
                    "auto" => OracleTransactionControl.Auto,
                    _ => null,
                },
                KeepAliveSeconds = Number(root, "keepAliveSeconds"),
                AutoDisconnectSeconds = Number(root, "autoDisconnectSeconds"),
                TimeZone = Text(root, "timeZone"),
                StartupScript = Text(root, "startupScript"),
            };
            return true;
        }
        catch (Exception exception) when (exception is FormatException or JsonException)
        {
            return false;
        }
    }

    private static string? Text(JsonElement root, string name) =>
        root.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String
            ? Blank(value.GetString())
            : null;

    private static int? Number(JsonElement root, string name) =>
        root.TryGetProperty(name, out var value)
        && value.ValueKind == JsonValueKind.Number
        && value.TryGetInt32(out var number)
            ? number
            : null;

    private static string Encode(byte[] json) =>
        Convert.ToBase64String(json).TrimEnd('=').Replace('+', '-').Replace('/', '_');

    private static string? Blank(string? text) => string.IsNullOrWhiteSpace(text) ? null : text.Trim();
}
