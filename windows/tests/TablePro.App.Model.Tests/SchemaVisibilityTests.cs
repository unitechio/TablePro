using TablePro.App.Model;
using Xunit;

namespace TablePro.App.Model.Tests;

public sealed class SchemaVisibilityTests
{
    private static readonly string[] All = ["CRM", "CATEGORIES", "CLASSES", "SYS"];

    [Fact]
    public void NoSavedChoiceShowsOnlyTheDefaultSchema()
    {
        Assert.Equal(["CRM"], SchemaVisibility.Shown(All, "CRM", null));
    }

    [Fact]
    public void SavedChoiceShowsExactlyTheTickedSchemas()
    {
        Assert.Equal(
            ["CRM", "CATEGORIES", "CLASSES"],
            SchemaVisibility.Shown(All, "CRM", ["categories", "CRM", "CLASSES", "GONE"]));
    }

    [Fact]
    public void EmptySavedChoiceFallsBackToTheDefaultSchema()
    {
        Assert.Equal(["CRM"], SchemaVisibility.Shown(All, "CRM", []));
    }

    [Fact]
    public void PatternMatchesWithWildcards()
    {
        Assert.True(SchemaVisibility.MatchesPattern("ETC_PAYMENT", "ETC_*"));
        Assert.True(SchemaVisibility.MatchesPattern("CRM", "c?m"));
        Assert.False(SchemaVisibility.MatchesPattern("CRM", "CS*"));
    }
}
