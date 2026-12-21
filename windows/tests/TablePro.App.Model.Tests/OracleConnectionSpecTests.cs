using System.Text;
using TablePro.Interop;

namespace TablePro.App.Model.Tests;

public sealed class OracleConnectionSpecTests
{
    private const string Descriptor =
        "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=db.example.com)(PORT=1522))"
        + "(CONNECT_DATA=(SERVICE_NAME=shop.example.com)))";

    [Fact]
    public void APlainServiceNameAndASidKeepTheirLegacyForms()
    {
        var service = OracleConnectionSpec.Parse("shop");
        var sid = OracleConnectionSpec.Parse("sid:XE");

        Assert.Equal(OracleConnectionType.Service, service.Type);
        Assert.Equal("shop", service.ServiceName);
        Assert.Equal("shop", service.ToDatabaseField());
        Assert.Equal(OracleConnectionType.Sid, sid.Type);
        Assert.Equal("XE", sid.Sid);
        Assert.Equal("sid:XE", sid.ToDatabaseField());
        Assert.Equal(string.Empty, OracleConnectionSpec.Parse(null).ToDatabaseField());
        Assert.Equal(string.Empty, OracleConnectionSpec.Parse("  ").ToDatabaseField());
    }

    [Fact]
    public void OptionsMoveAServiceNameIntoTheVersionedFormAndBack()
    {
        var spec = new OracleConnectionSpec
        {
            Type = OracleConnectionType.Service,
            ServiceName = "shop",
            ReadOnly = true,
            TransactionControl = OracleTransactionControl.Auto,
            KeepAliveSeconds = 60,
            AutoDisconnectSeconds = 900,
            TimeZone = "Asia/Bangkok",
            StartupScript = "ALTER SESSION SET NLS_DATE_FORMAT='YYYY-MM-DD';",
            HelperPath = @"C:\tools\tablepro-oracle-helper.exe",
        };

        var field = spec.ToDatabaseField();
        var back = OracleConnectionSpec.Parse(field);

        Assert.StartsWith("ora:v1:", field);
        Assert.DoesNotContain('=', field["ora:v1:".Length..]);
        Assert.Equal(spec, back);
    }

    [Fact]
    public void TheVersionedFormIsBase64UrlJsonWithCamelCaseFields()
    {
        var spec = new OracleConnectionSpec
        {
            Type = OracleConnectionType.Tns,
            TnsAlias = "SHOP",
            Descriptor = Descriptor,
            Driver = OracleDriver.Oci,
            InstantClientDir = @"C:\oracle\instantclient_23_7",
        };

        var field = spec.ToDatabaseField();
        var encoded = field["ora:v1:".Length..].Replace('-', '+').Replace('_', '/');
        var json = Encoding.UTF8.GetString(
            Convert.FromBase64String(encoded.PadRight(encoded.Length + ((4 - (encoded.Length % 4)) % 4), '=')));

        Assert.Contains("\"type\":\"tns\"", json);
        Assert.Contains("\"tnsAlias\":\"SHOP\"", json);
        Assert.Contains("\"driver\":\"oci\"", json);
        Assert.Contains("\"instantClientDir\"", json);
        Assert.Equal(spec, OracleConnectionSpec.Parse(field));
    }

    [Fact]
    public void DefaultsAreLeftOutAndAnUnreadableSpecIsNotAServiceName()
    {
        var spec = new OracleConnectionSpec
        {
            Type = OracleConnectionType.Url,
            Url = "jdbc:oracle:thin:@//db:1521/shop",
            Driver = OracleDriver.Thin,
            ReadOnly = false,
            TransactionControl = OracleTransactionControl.Manual,
            KeepAliveSeconds = 0,
        };

        var back = OracleConnectionSpec.Parse(spec.ToDatabaseField());
        var broken = OracleConnectionSpec.Parse("ora:v1:not-base64!!");

        Assert.Equal(spec.Url, back.Url);
        Assert.Null(back.ReadOnly);
        Assert.Null(back.TransactionControl);
        Assert.Null(back.KeepAliveSeconds);
        Assert.Equal(OracleConnectionType.Url, broken.Type);
        Assert.False(OracleConnectionSpec.TryParseUrl(broken.Url, out _));
    }

    [Theory]
    [InlineData("jdbc:oracle:thin:@db.example.com:1521:XE", OracleConnectionType.Sid, "db.example.com", 1521, null, "XE")]
    [InlineData("jdbc:oracle:thin:@//db.example.com:1522/shop", OracleConnectionType.Service, "db.example.com", 1522, "shop", null)]
    [InlineData("jdbc:oracle:thin:@//db.example.com/shop", OracleConnectionType.Service, "db.example.com", null, "shop", null)]
    [InlineData("oracle://db.example.com:1521/shop", OracleConnectionType.Service, "db.example.com", 1521, "shop", null)]
    [InlineData("//db.example.com:1521/shop", OracleConnectionType.Service, "db.example.com", 1521, "shop", null)]
    [InlineData("sid:XE", OracleConnectionType.Sid, "", null, null, "XE")]
    [InlineData("jdbc:oracle:thin:@:15211:portal1", OracleConnectionType.Sid, "localhost", 15211, null, "portal1")]
    [InlineData("jdbc:oracle:thin:@//:1521/shop", OracleConnectionType.Service, "localhost", 1521, "shop", null)]
    [InlineData("oracle://:1521/shop", OracleConnectionType.Service, "localhost", 1521, "shop", null)]
    public void UrlsNameTheirHostPortAndDatabase(
        string url, OracleConnectionType type, string host, int? port, string? service, string? sid)
    {
        Assert.True(OracleConnectionSpec.TryParseUrl(url, out var parts));
        Assert.Equal((type, host, port, service, sid), (parts.Type, parts.Host, parts.Port, parts.ServiceName, parts.Sid));
    }

    [Fact]
    public void UrlsCarryCredentialsDriversAliasesAndDescriptors()
    {
        Assert.True(OracleConnectionSpec.TryParseUrl(
            "oracle://scott:tiger@db.example.com:1521/shop", out var uri));
        Assert.True(OracleConnectionSpec.TryParseUrl(
            "jdbc:oracle:oci:scott/tiger@SHOP_TNS", out var alias));
        Assert.True(OracleConnectionSpec.TryParseUrl(
            "jdbc:oracle:thin:@(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=db)(PORT=1521))"
            + "(CONNECT_DATA=(SID=XE)))",
            out var longForm));
        Assert.True(OracleConnectionSpec.TryParseUrl("oracle://db.example.com:1521?sid=XE", out var byQuery));

        Assert.Equal(("scott", "tiger"), (uri.UserName, uri.Password));
        Assert.Equal((OracleConnectionType.Tns, "SHOP_TNS", OracleDriver.Oci), (alias.Type, alias.TnsAlias, alias.Driver));
        Assert.Equal(("scott", "tiger"), (alias.UserName, alias.Password));
        Assert.Equal((OracleConnectionType.LongForm, "db", "XE"), (longForm.Type, longForm.Host, longForm.Sid));
        Assert.Equal((OracleConnectionType.Sid, "XE"), (byQuery.Type, byQuery.Sid));
    }

    [Theory]
    [InlineData("")]
    [InlineData("shop")]
    [InlineData("jdbc:oracle:thin:@db:1521")]
    [InlineData("jdbc:oracle:thin:@//db:99999/shop")]
    [InlineData("oracle://db.example.com:1521")]
    [InlineData("sid:")]
    [InlineData("postgres://db/shop")]
    public void TextThatNamesNoOracleDatabaseIsRefused(string url) =>
        Assert.False(OracleConnectionSpec.TryParseUrl(url, out _));

    [Fact]
    public void TheUrlIsBuiltFromTheFieldsAndParsesBack()
    {
        var service = new OracleConnectionSpec { ServiceName = "shop" };
        var sid = new OracleConnectionSpec { Type = OracleConnectionType.Sid, Sid = "XE" };
        var tns = new OracleConnectionSpec { Type = OracleConnectionType.Tns, TnsAlias = "SHOP" };

        Assert.Equal("jdbc:oracle:thin:@//db:1522/shop", service.BuildUrl("db", 1522));
        Assert.Equal("jdbc:oracle:thin:@db:1521:XE", sid.BuildUrl("db", 1521));
        Assert.Equal("jdbc:oracle:thin:@SHOP", tns.BuildUrl("db", 1521));
        Assert.True(OracleConnectionSpec.TryParseUrl(service.BuildUrl("db", 1522), out var parts));
        Assert.Equal("shop", parts.ServiceName);
        // An empty host stays empty in the URL, as DataGrip writes it, and reads back as this computer.
        var portal = new OracleConnectionSpec { Type = OracleConnectionType.Sid, Sid = "portal1" };
        Assert.Equal("jdbc:oracle:thin:@:15211:portal1", portal.BuildUrl(string.Empty, 15211));
        Assert.True(OracleConnectionSpec.TryParseUrl(sid.BuildUrl(string.Empty, 15211), out var local));
        Assert.Equal(("localhost", 15211), (local.Host, local.Port));
    }

    [Fact]
    public void ADescriptorNamesItsAddressAndABrokenOneIsRefused()
    {
        Assert.True(OracleConnectionSpec.TryParseDescriptor(Descriptor, out var parts));
        Assert.Equal(("db.example.com", 1522, "shop.example.com", null),
            (parts.Host, parts.Port, parts.ServiceName, parts.Sid));
        Assert.False(OracleConnectionSpec.TryParseDescriptor("(DESCRIPTION=(ADDRESS=", out _));
        Assert.False(OracleConnectionSpec.TryParseDescriptor("db:1521/shop", out _));
        Assert.False(OracleConnectionSpec.TryParseDescriptor(string.Empty, out _));
    }

    [Fact]
    public void ATnsNamesFileGivesEveryAliasWithItsDescriptor()
    {
        var aliases = OracleConnectionSpec.ParseTnsNames(
            """
            # The shop databases
            SHOP, SHOP.WORLD =
              (DESCRIPTION =
                (ADDRESS = (PROTOCOL = TCP)(HOST = db.example.com)(PORT = 1521))
                (CONNECT_DATA = (SERVICE_NAME = shop)))

            XE =
              (DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=localhost)(PORT=1521))
                (CONNECT_DATA=(SID=XE)))

            IFILE = C:\oracle\network\admin\other.ora
            """);

        Assert.Equal(3, aliases.Count);
        Assert.True(OracleConnectionSpec.TryParseDescriptor(aliases["SHOP"], out var shop));
        Assert.Equal(("db.example.com", "shop"), (shop.Host, shop.ServiceName));
        Assert.True(OracleConnectionSpec.TryParseDescriptor(aliases["xe"], out var xe));
        Assert.Equal("XE", xe.Sid);
        Assert.False(aliases.ContainsKey("IFILE"));
    }
}

public sealed class OracleConnectionDraftTests
{
    private static readonly DatabaseEngine Oracle = new("oracle", "Oracle", DataModel.Relational, 1521, []);

    private const string Descriptor =
        "(DESCRIPTION=(ADDRESS=(PROTOCOL=TCP)(HOST=db.example.com)(PORT=1522))"
        + "(CONNECT_DATA=(SERVICE_NAME=shop)))";

    [Fact]
    public void APureServiceOrSidSavesInItsLegacyForm()
    {
        var service = ConnectionDraft.New(Oracle);
        service.Database = "shop";
        var sid = ConnectionDraft.New(Oracle);
        sid.OracleType = OracleConnectionType.Sid;
        sid.OracleSid = "XE";

        Assert.Equal("shop", service.ToConnection().Database);
        Assert.Equal("sid:XE", sid.ToConnection().Database);
        Assert.Empty(service.Validate());
        Assert.Empty(sid.Validate());
    }

    [Fact]
    public void ASavedSpecFillsTheFormAndSavesBackUnchanged()
    {
        var spec = new OracleConnectionSpec
        {
            Type = OracleConnectionType.Tns,
            TnsAlias = "SHOP",
            Descriptor = Descriptor,
            ReadOnly = true,
        };
        var saved = new SavedConnection(
            Guid.NewGuid(), "shop", "oracle", "db.example.com", 1522, spec.ToDatabaseField(), "scott",
            TlsSettings.Disabled);

        var draft = ConnectionDraft.From(saved, Oracle);
        var back = draft.ToConnection();

        Assert.Equal(OracleConnectionType.Tns, draft.OracleType);
        Assert.Equal("SHOP", draft.OracleTnsAlias);
        Assert.Equal(Descriptor, draft.OracleDescriptor);
        Assert.Empty(draft.Validate());
        Assert.Equal(saved.Database, back.Database);
        Assert.Equal(("db.example.com", 1522), (back.Host, back.Port));
    }

    [Fact]
    public void EachTypeNamesTheFieldItStillNeeds()
    {
        var draft = ConnectionDraft.New(Oracle);
        var service = draft.Validate();
        draft.OracleType = OracleConnectionType.Sid;
        var sid = draft.Validate();
        draft.OracleType = OracleConnectionType.Tns;
        var tns = draft.Validate();
        draft.OracleType = OracleConnectionType.LongForm;
        draft.OracleDescriptor = "(DESCRIPTION=";
        var longForm = draft.Validate();
        draft.OracleType = OracleConnectionType.Url;
        draft.OracleUrl = "not a url";
        var url = draft.Validate();

        Assert.Equal([new FieldError(FormField.OracleServiceName, FieldProblem.Required)], service);
        Assert.Equal([new FieldError(FormField.OracleSid, FieldProblem.Required)], sid);
        Assert.Equal(
            [
                new FieldError(FormField.OracleTnsAlias, FieldProblem.Required),
                new FieldError(FormField.OracleDescriptor, FieldProblem.Required),
            ],
            tns);
        Assert.Equal([new FieldError(FormField.OracleDescriptor, FieldProblem.Invalid)], longForm);
        Assert.Equal([new FieldError(FormField.OracleUrl, FieldProblem.Invalid)], url);
    }

    [Fact]
    public void AUrlConnectionSavesTheAddressItNamesAndItsOptions()
    {
        var draft = ConnectionDraft.New(Oracle);
        draft.OracleType = OracleConnectionType.Url;
        draft.OracleUrl = "jdbc:oracle:thin:@//db.example.com:1522/shop";
        draft.OracleReadOnly = true;
        draft.OracleKeepAlive = "60";
        draft.OracleHelperPath = @"C:\tools\tablepro-oracle-helper.exe";

        var saved = draft.ToConnection();
        var spec = OracleConnectionSpec.Parse(saved.Database);

        Assert.Empty(draft.Validate());
        Assert.Equal(("db.example.com", 1522), (saved.Host, saved.Port));
        Assert.Equal(OracleConnectionType.Url, spec.Type);
        Assert.Equal(true, spec.ReadOnly);
        Assert.Equal(60, spec.KeepAliveSeconds);
    }

    [Fact]
    public void AnEmptyHostMeansThisComputerAndSavesAsLocalhost()
    {
        var draft = ConnectionDraft.New(Oracle);
        draft.Host = string.Empty;
        draft.Port = "15211";
        draft.OracleType = OracleConnectionType.Sid;
        draft.OracleSid = "portal1";

        var saved = draft.ToConnection();

        Assert.Empty(draft.Validate());
        Assert.Equal(("localhost", 15211, "sid:portal1"), (saved.Host, saved.Port, saved.Database));
    }

    [Fact]
    public void SwitchingToSidKeepsThePortAndSavesTheSidNotAServiceName()
    {
        var draft = ConnectionDraft.New(Oracle);
        draft.Host = "db.example.com";
        draft.Port = "15211";
        draft.Database = "shop";
        draft.OracleType = OracleConnectionType.Sid;
        draft.OracleSid = "portal1";

        var saved = draft.ToConnection();
        var back = ConnectionDraft.From(saved, Oracle);

        Assert.Equal(("db.example.com", 15211, "sid:portal1"), (saved.Host, saved.Port, saved.Database));
        Assert.Equal("15211", back.Port);
        Assert.Equal(OracleConnectionType.Sid, back.OracleType);
        Assert.Equal("portal1", back.OracleSid);
        Assert.Equal(string.Empty, back.Database);
    }

    [Fact]
    public void BadSecondsAreNamed()
    {
        var draft = ConnectionDraft.New(Oracle);
        draft.Database = "shop";
        draft.OracleKeepAlive = "soon";
        draft.OracleAutoDisconnect = "999999";

        Assert.Equal(
            [
                new FieldError(FormField.OracleKeepAlive, FieldProblem.NotANumber),
                new FieldError(FormField.OracleAutoDisconnect, FieldProblem.OutOfRange),
            ],
            draft.Validate());
    }
}
