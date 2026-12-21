namespace TablePro.Editor.Model.Tests;

public sealed class DiagnosticsTests
{
    [Theory]
    [InlineData(0, "0 ms")]
    [InlineData(12, "12 ms")]
    [InlineData(999, "999 ms")]
    [InlineData(1000, "1 s")]
    [InlineData(1500, "1.5 s")]
    [InlineData(59_000, "59 s")]
    [InlineData(90_000, "1 m 30 s")]
    public void ElapsedTextStaysGutterShort(double milliseconds, string expected)
    {
        var mark = new StatementExecutionMark(0, TimeSpan.FromMilliseconds(milliseconds));
        Assert.Equal(expected, mark.ElapsedText);
    }

    [Fact]
    public void ANegativeElapsedReadsAsZero()
    {
        Assert.Equal("0 ms", new StatementExecutionMark(3, TimeSpan.FromMilliseconds(-5)).ElapsedText);
    }

    [Fact]
    public void ADiagnosticPastTheDocumentClampsToItsEnd()
    {
        var diagnostic = new EditorDiagnostic(90, 50, "boom").ClampedTo(100);
        Assert.Equal(90, diagnostic.Start);
        Assert.Equal(10, diagnostic.Length);
        Assert.Equal(100, diagnostic.End);

        var stale = new EditorDiagnostic(500, 10, "gone").ClampedTo(100);
        Assert.Equal(100, stale.Start);
        Assert.Equal(0, stale.Length);
    }
}
