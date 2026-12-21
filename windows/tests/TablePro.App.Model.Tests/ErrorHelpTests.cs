namespace TablePro.App.Model.Tests;

public sealed class ErrorHelpTests
{
    [Theory]
    [InlineData("ORA-12541: TNS:no listener", "ORA-12541")]
    [InlineData("ora-01017: invalid username/password", "ORA-01017")]
    [InlineData("TNS-12541: Cannot connect. No listener at host localhost port 1521", "TNS-12541")]
    [InlineData("PLS-00201: identifier 'X' must be declared", "PLS-00201")]
    [InlineData("connection refused", null)]
    [InlineData("", null)]
    [InlineData(null, null)]
    public void TheOracleCodeIsReadFromTheMessage(string? message, string? expected) =>
        Assert.Equal(expected, ErrorHelp.CodeOf(message));

    [Fact]
    public void SearchAndTroubleshootingNameTheCode()
    {
        const string message = "ORA-12541: TNS:no listener";
        Assert.Equal(
            "https://www.google.com/search?q=Oracle%20ORA-12541",
            ErrorHelp.SearchUri(message).AbsoluteUri);
        Assert.Equal(
            "https://docs.oracle.com/error-help/db/ora-12541/",
            ErrorHelp.TroubleshootingUri(message)?.AbsoluteUri);
    }

    [Fact]
    public void WithoutACodeTheSearchTakesTheFirstLineAndThereIsNoVendorPage()
    {
        const string message = "connection refused\nat db.example:1521";
        Assert.Equal(
            "https://www.google.com/search?q=connection%20refused",
            ErrorHelp.SearchUri(message).AbsoluteUri);
        Assert.Null(ErrorHelp.TroubleshootingUri(message));
    }
}
