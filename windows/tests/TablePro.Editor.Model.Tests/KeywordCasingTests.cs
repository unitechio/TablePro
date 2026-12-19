namespace TablePro.Editor.Model.Tests;

public sealed class KeywordCasingTests
{
    private const byte Keyword = 1;
    private const byte StringLiteral = 2;

    [Fact]
    public void OnlyKeywordSpansChangeCase()
    {
        var text = "select name from t where note = 'from'";
        SyntaxSpan[] spans =
        [
            new(0, 6, Keyword),
            new(12, 4, Keyword),
            new(19, 5, Keyword),
            new(32, 6, StringLiteral),
        ];

        Assert.Equal(
            "SELECT name FROM t WHERE note = 'from'",
            KeywordCasing.Uppercase(text, spans, Keyword));
    }

    [Fact]
    public void TextWithNoLowercaseKeywordIsKeptAsItIs()
    {
        Assert.Equal("SELECT 1", KeywordCasing.Uppercase("SELECT 1", [new SyntaxSpan(0, 6, Keyword)], Keyword));
        Assert.Equal("select 1", KeywordCasing.Uppercase("select 1", [], Keyword));
    }
}
