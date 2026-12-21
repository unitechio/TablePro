using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using TablePro.DataGrid.Model;
using TablePro.Graphics;

namespace TablePro.DataGrid;

// What the host can do beyond the grid itself, for BuildContextMenu. Run receives every command the grid
// cannot run alone (Copy and Copy with headers it runs itself); a flag left false, or Run left null,
// keeps its item disabled rather than offering what nobody would carry out.
public sealed class GridMenuHost
{
    public bool CanPaste { get; init; }

    public bool CanFilterByValue { get; init; }

    public bool HasReferencedRow { get; init; }

    public bool CanExport { get; init; }

    // The foreign-key item's words, naming the referenced table where the host knows it. Null reads the
    // host string GridMenuGoToReferenced; with neither, the item is left out instead of showing blank.
    public string? ReferencedLabel { get; init; }

    public Action<GridMenuCommand>? Run { get; init; }
}

public sealed partial class DataGridView
{
    // The grid's context menu, built by the control so every host offers the same commands in the same
    // order with the same enable rules (GridMenuState). The host shows it from its ContextRequested
    // handler, after the grid has moved the selection under the pointer, and runs what Run is handed.
    public MenuFlyout BuildContextMenu(GridMenuHost? host = null)
    {
        var runnable = host?.Run is not null;
        var context = new GridMenuContext(
            HasRows: RowCount > 0,
            HasSelection: !SelectionRange.IsEmpty,
            Editable: IsEditable && runnable,
            CanPaste: runnable && host!.CanPaste,
            CanFilterByValue: runnable && host!.CanFilterByValue,
            HasReferencedRow: runnable && host!.HasReferencedRow,
            CanExport: runnable && host!.CanExport);
        var menu = new MenuFlyout();

        MenuFlyoutItem Item(GridMenuCommand command, string key, string? label = null)
        {
            var item = new MenuFlyoutItem
            {
                Text = label ?? HostStrings.Get(key),
                IsEnabled = GridMenuState.IsEnabled(command, context),
            };
            AutomationProperties.SetAutomationId(item, key);
            item.Click += (_, _) =>
            {
                if (command == GridMenuCommand.Copy)
                {
                    _ = CopySelectionAsync();
                }
                else if (command == GridMenuCommand.CopyWithHeaders)
                {
                    _ = CopySelectionAsync(withHeaders: true);
                }
                else
                {
                    host?.Run?.Invoke(command);
                }
            };
            return item;
        }

        menu.Items.Add(Item(GridMenuCommand.Copy, "GridMenuCopy"));
        menu.Items.Add(Item(GridMenuCommand.CopyWithHeaders, "GridMenuCopyWithHeaders"));
        var copyAs = new MenuFlyoutSubItem
        {
            Text = HostStrings.Get("GridMenuCopyAs"),
            IsEnabled = GridMenuState.IsEnabled(GridMenuCommand.CopyAsCsv, context),
        };
        AutomationProperties.SetAutomationId(copyAs, "GridMenuCopyAs");
        copyAs.Items.Add(Item(GridMenuCommand.CopyAsCsv, "GridMenuCopyAsCsv"));
        copyAs.Items.Add(Item(GridMenuCommand.CopyAsCsvWithHeaders, "GridMenuCopyAsCsvWithHeaders"));
        copyAs.Items.Add(Item(GridMenuCommand.CopyAsJson, "GridMenuCopyAsJson"));
        copyAs.Items.Add(Item(GridMenuCommand.CopyAsMarkdown, "GridMenuCopyAsMarkdown"));
        copyAs.Items.Add(new MenuFlyoutSeparator());
        copyAs.Items.Add(Item(GridMenuCommand.CopyAsInsert, "GridMenuCopyAsInsert"));
        copyAs.Items.Add(Item(GridMenuCommand.CopyAsInClause, "GridMenuCopyAsInClause"));
        menu.Items.Add(copyAs);
        menu.Items.Add(Item(GridMenuCommand.Paste, "GridMenuPaste"));
        menu.Items.Add(new MenuFlyoutSeparator());
        var setValue = new MenuFlyoutSubItem
        {
            Text = HostStrings.Get("GridMenuSetValue"),
            IsEnabled = GridMenuState.IsEnabled(GridMenuCommand.SetNull, context),
        };
        AutomationProperties.SetAutomationId(setValue, "GridMenuSetValue");
        setValue.Items.Add(Item(GridMenuCommand.SetNull, "GridMenuNull"));
        setValue.Items.Add(Item(GridMenuCommand.SetDefault, "GridMenuDefault"));
        menu.Items.Add(setValue);
        menu.Items.Add(Item(GridMenuCommand.Duplicate, "GridMenuDuplicate"));
        menu.Items.Add(Item(GridMenuCommand.Delete, "GridMenuDelete"));
        menu.Items.Add(new MenuFlyoutSeparator());
        menu.Items.Add(Item(GridMenuCommand.FilterByValue, "GridMenuLocalFilterByCell"));
        var referenced = host?.ReferencedLabel ?? HostStrings.Get("GridMenuGoToReferenced");
        if (!string.IsNullOrEmpty(referenced))
        {
            menu.Items.Add(Item(GridMenuCommand.GoToReferenced, "GridMenuGoToReferenced", referenced));
        }
        menu.Items.Add(Item(GridMenuCommand.Export, "GridMenuExportClipboard"));
        return menu;
    }
}
