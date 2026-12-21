namespace TablePro.DataGrid.Model;

// Every command the grid's context menu can offer, in the order DataGrip groups them. The control builds
// the menu from these; the host only says what it can do and runs the command it is handed.
public enum GridMenuCommand
{
    Copy,
    CopyWithHeaders,
    CopyAsCsv,
    CopyAsCsvWithHeaders,
    CopyAsJson,
    CopyAsMarkdown,
    CopyAsInsert,
    CopyAsInClause,
    Paste,
    SetNull,
    SetDefault,
    Duplicate,
    Delete,
    FilterByValue,
    GoToReferenced,
    Export,
}

// What the host can do with the selection right now. Editable is the grid's own word; the rest are the
// host's, because only it knows whether a paste, a filter, a foreign key or an export is on offer.
public readonly record struct GridMenuContext(
    bool HasRows,
    bool HasSelection,
    bool Editable,
    bool CanPaste,
    bool CanFilterByValue,
    bool HasReferencedRow,
    bool CanExport);

// Which menu commands the context leaves enabled, so the menu, a toolbar and a shortcut agree.
public static class GridMenuState
{
    public static bool IsEnabled(GridMenuCommand command, GridMenuContext context) => command switch
    {
        GridMenuCommand.Copy or GridMenuCommand.CopyWithHeaders or GridMenuCommand.CopyAsCsv
            or GridMenuCommand.CopyAsCsvWithHeaders or GridMenuCommand.CopyAsJson or GridMenuCommand.CopyAsMarkdown
            or GridMenuCommand.CopyAsInsert or GridMenuCommand.CopyAsInClause =>
            context.HasRows && context.HasSelection,
        GridMenuCommand.Paste => context.Editable && context.CanPaste,
        GridMenuCommand.SetNull or GridMenuCommand.SetDefault or GridMenuCommand.Duplicate
            or GridMenuCommand.Delete => context.Editable && context.HasSelection,
        GridMenuCommand.FilterByValue => context.HasSelection && context.CanFilterByValue,
        GridMenuCommand.GoToReferenced => context.HasSelection && context.HasReferencedRow,
        GridMenuCommand.Export => context.HasRows && context.CanExport,
        _ => false,
    };

    public static IReadOnlyList<GridMenuCommand> Enabled(GridMenuContext context) =>
        Enum.GetValues<GridMenuCommand>().Where(command => IsEnabled(command, context)).ToArray();
}
