namespace TablePro.DataGrid.Model.Tests;

public sealed class GridMenuTests
{
    private static readonly GridMenuContext Full = new(
        HasRows: true, HasSelection: true, Editable: true, CanPaste: true,
        CanFilterByValue: true, HasReferencedRow: true, CanExport: true);

    [Fact]
    public void AFullContextEnablesEveryCommand()
    {
        Assert.Equal(Enum.GetValues<GridMenuCommand>().Length, GridMenuState.Enabled(Full).Count);
    }

    [Fact]
    public void AReadOnlyGridKeepsCopyFilterForeignKeyAndExportOnly()
    {
        var context = Full with { Editable = false };
        Assert.True(GridMenuState.IsEnabled(GridMenuCommand.Copy, context));
        Assert.True(GridMenuState.IsEnabled(GridMenuCommand.CopyAsInsert, context));
        Assert.True(GridMenuState.IsEnabled(GridMenuCommand.FilterByValue, context));
        Assert.True(GridMenuState.IsEnabled(GridMenuCommand.GoToReferenced, context));
        Assert.True(GridMenuState.IsEnabled(GridMenuCommand.Export, context));
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.Paste, context));
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.SetNull, context));
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.SetDefault, context));
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.Duplicate, context));
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.Delete, context));
    }

    [Fact]
    public void NoRowsOrNoSelectionDisablesWhatNeedsThem()
    {
        var empty = Full with { HasRows = false, HasSelection = false };
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.Copy, empty));
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.Export, empty));
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.Delete, empty));
        // Pasting into an empty editable grid still adds rows.
        Assert.True(GridMenuState.IsEnabled(GridMenuCommand.Paste, empty));
    }

    [Fact]
    public void HostAbilitiesGateTheirOwnCommands()
    {
        var context = Full with { CanPaste = false, CanFilterByValue = false, HasReferencedRow = false, CanExport = false };
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.Paste, context));
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.FilterByValue, context));
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.GoToReferenced, context));
        Assert.False(GridMenuState.IsEnabled(GridMenuCommand.Export, context));
        Assert.True(GridMenuState.IsEnabled(GridMenuCommand.SetNull, context));
    }
}
