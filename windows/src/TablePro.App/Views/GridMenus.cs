using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using TablePro.App.Model;
using TablePro.App.Services;
using TablePro.DataGrid;

namespace TablePro.App.Views;

// What a results grid's menu holds in every tab, and where it opens.
internal static class GridMenus
{
    private static readonly (CopyAs Format, string Text)[] CopyFormats =
    [
        (CopyAs.Csv, "GridMenuCopyAsCsv"),
        (CopyAs.CsvWithHeaders, "GridMenuCopyAsCsvWithHeaders"),
        (CopyAs.Json, "GridMenuCopyAsJson"),
        (CopyAs.Markdown, "GridMenuCopyAsMarkdown"),
        (CopyAs.Insert, "GridMenuCopyAsInsert"),
        (CopyAs.InClause, "GridMenuCopyAsInClause"),
    ];

    public static MenuFlyoutItem Item(string text, bool enabled, Action invoke, Symbol? icon = null)
    {
        var item = new MenuFlyoutItem { Text = Strings.Get(text), IsEnabled = enabled };
        if (icon is { } symbol)
        {
            item.Icon = new SymbolIcon(symbol);
        }

        item.Click += (_, _) => invoke();
        return item;
    }

    // The header menu's Wrap text, checked while the tab's rows wrap, as View > Wrap text is.
    public static ToggleMenuFlyoutItem WrapText(ITabContent tab)
    {
        var wraps = tab.WrapsText ?? false;
        var item = new ToggleMenuFlyoutItem
        {
            Text = Strings.Get("GridMenuWrapText"),
            IsChecked = wraps,
            IsEnabled = tab.WrapsText is not null,
        };
        AutomationProperties.SetAutomationId(item, "GridMenuWrapText");
        item.Click += (_, _) => tab.SetWrapsText(!wraps);
        return item;
    }

    public static MenuFlyoutItem Copy(DataGridView grid)
    {
        var item = Item(
            "GridMenuCopy", grid.RowCount > 0, async () => await grid.CopySelectionAsync().ConfigureAwait(true), Symbol.Copy);
        item.KeyboardAcceleratorTextOverride = DisplaySettings.KeyLabel("copy");
        return item;
    }

    // Copy, Copy with headers and, over a set's rows, Copy as with the formats the Edit menu has.
    public static void AddCopies(MenuFlyout menu, DataGridView grid, GridRowsClipboard? rows)
    {
        menu.Items.Add(Copy(grid));
        var headers = Item(
            "GridMenuCopyWithHeaders",
            grid.RowCount > 0,
            async () => await grid.CopySelectionAsync(withHeaders: true).ConfigureAwait(true));
        headers.KeyboardAcceleratorTextOverride = DisplaySettings.KeyLabel("copyWithHeaders");
        AutomationProperties.SetAutomationId(headers, "GridMenuCopyWithHeaders");
        menu.Items.Add(headers);
        if (rows is null)
        {
            return;
        }

        var copyAs = new MenuFlyoutSubItem { Text = Strings.Get("GridMenuCopyAs"), IsEnabled = grid.RowCount > 0 };
        AutomationProperties.SetAutomationId(copyAs, "GridMenuCopyAs");
        foreach (var (format, text) in CopyFormats)
        {
            // The SQL ones apart, as the Edit menu has them.
            if (format == CopyAs.Insert)
            {
                copyAs.Items.Add(new MenuFlyoutSeparator());
            }

            var item = Item(text, rows.CanCopyAs(format), async () => await rows.CopyAsAsync(format).ConfigureAwait(true));
            AutomationProperties.SetAutomationId(item, text);
            copyAs.Items.Add(item);
        }

        menu.Items.Add(copyAs);
    }

    public static MenuFlyoutItem Paste(GridRowsClipboard rows)
    {
        var item = Item("GridMenuPaste", rows.CanPaste, async () => await rows.PasteAsync().ConfigureAwait(true), Symbol.Paste);
        item.KeyboardAcceleratorTextOverride = DisplaySettings.KeyLabel("paste");
        AutomationProperties.SetAutomationId(item, "GridMenuPaste");
        return item;
    }

    public static MenuFlyoutItem ViewValue(ResultsPane results) =>
        Item("GridMenuViewValue", results.CanViewValue, async () => await results.ViewValueAsync().ConfigureAwait(true));

    // What every results grid offers over the rows it holds, in a data tool's order: the record and
    // the aggregate, the view turned or filtered locally, then go to, search and the clipboard.
    public static void AddViewItems(MenuFlyout menu, ResultsPane results)
    {
        var grid = results.GridView;
        var record = Item(
            "GridMenuRecord", results.CanViewValue, async () => await results.ShowRecordAsync().ConfigureAwait(true));
        AutomationProperties.SetAutomationId(record, "GridMenuRecord");
        menu.Items.Add(record);
        menu.Items.Add(ViewValue(results));
        var aggregate = new MenuFlyoutSubItem
        {
            Text = Strings.Get("GridMenuAggregate"),
            IsEnabled = grid.RowCount > 0,
        };
        AutomationProperties.SetAutomationId(aggregate, "GridMenuAggregate");
        aggregate.Items.Add(Item(
            "GridMenuAggregateView", true, async () => await results.ShowAggregateAsync().ConfigureAwait(true)));
        aggregate.Items.Add(new MenuFlyoutSeparator());
        foreach (var (kind, text) in new[]
        {
            (ResultsPane.Aggregate.Sum, "GridMenuCopySum"),
            (ResultsPane.Aggregate.Average, "GridMenuCopyAverage"),
            (ResultsPane.Aggregate.Count, "GridMenuCopyCount"),
            (ResultsPane.Aggregate.Minimum, "GridMenuCopyMinimum"),
            (ResultsPane.Aggregate.Maximum, "GridMenuCopyMaximum"),
        })
        {
            var copy = Item(text, true, async () => await results.CopyAggregateAsync(kind).ConfigureAwait(true));
            AutomationProperties.SetAutomationId(copy, text);
            aggregate.Items.Add(copy);
        }

        menu.Items.Add(aggregate);
        menu.Items.Add(new MenuFlyoutSeparator());
        var transpose = new ToggleMenuFlyoutItem
        {
            Text = Strings.Get("GridMenuTranspose"),
            IsChecked = results.Transposed,
            IsEnabled = results.CanTranspose || results.Transposed,
        };
        AutomationProperties.SetAutomationId(transpose, "GridMenuTranspose");
        transpose.Click += (_, _) => results.SetTransposed(!results.Transposed);
        menu.Items.Add(transpose);
        var local = new MenuFlyoutSubItem
        {
            Text = Strings.Get("GridMenuLocalFilter"),
            Icon = new SymbolIcon(Symbol.Filter),
            IsEnabled = results.CanLocalFilter || results.LocalFilterActive,
        };
        AutomationProperties.SetAutomationId(local, "GridMenuLocalFilter");
        local.Items.Add(Item(
            "GridMenuLocalFilterByCell",
            results.CanLocalFilter && results.CanViewValue,
            async () => await results.LocalFilterByCellAsync().ConfigureAwait(true)));
        local.Items.Add(Item(
            "GridMenuLocalFilterContains",
            results.CanLocalFilter,
            async () => await results.LocalFilterContainsAsync().ConfigureAwait(true)));
        local.Items.Add(Item("GridMenuLocalFilterClear", results.LocalFilterActive, results.ClearLocalFilter));
        menu.Items.Add(local);
        menu.Items.Add(new MenuFlyoutSeparator());
        var goTo = Item("GridMenuGoToRow", grid.RowCount > 0, results.GoToRow);
        AutomationProperties.SetAutomationId(goTo, "GridMenuGoToRow");
        menu.Items.Add(goTo);
        var find = Item("GridMenuFind", results.CanFind, results.OpenFind, Symbol.Find);
        find.KeyboardAcceleratorTextOverride = DisplaySettings.KeyLabel("find");
        AutomationProperties.SetAutomationId(find, "GridMenuFind");
        menu.Items.Add(find);
        var clipboard = Item(
            "GridMenuExportClipboard",
            grid.RowCount > 0,
            async () => await results.ExportToClipboardAsync().ConfigureAwait(true));
        AutomationProperties.SetAutomationId(clipboard, "GridMenuExportClipboard");
        menu.Items.Add(clipboard);
        var info = Item(
            "GridMenuColumnInfo",
            results.Columns.Count > 0,
            async () => await results.ShowColumnInfoAsync().ConfigureAwait(true));
        AutomationProperties.SetAutomationId(info, "GridMenuColumnInfo");
        menu.Items.Add(info);
    }

    // Revert as a pair: the last edit undone, or every pending change discarded after its question.
    public static MenuFlyoutSubItem Revert(bool canUndo, Action undo, bool canDiscard, Func<Task> discard)
    {
        var menu = new MenuFlyoutSubItem
        {
            Text = Strings.Get("GridMenuRevert"),
            Icon = new SymbolIcon(Symbol.Undo),
            IsEnabled = canUndo || canDiscard,
        };
        AutomationProperties.SetAutomationId(menu, "GridMenuRevert");
        menu.Items.Add(Item("GridMenuRevertLast", canUndo, undo));
        menu.Items.Add(Item(
            "GridMenuRevertAll", canDiscard, async () => await discard().ConfigureAwait(true)));
        return menu;
    }

    public static MenuFlyoutItem CopyColumnName(DataGridView grid, int column)
    {
        var name = column >= 0 && column < grid.ColumnCount && grid.Data is { } data
            ? data.GetColumnName(column)
            : string.Empty;
        var item = Item("GridMenuCopyColumnName", name.Length > 0, () => ResultsPane.CopyText(name));
        AutomationProperties.SetAutomationId(item, "GridMenuCopyColumnName");
        return item;
    }

    // From the keyboard the menu opens at the cell it acts on, not over the editor; a pointer's opens where it was.
    public static void Show(MenuFlyout menu, DataGridView grid, ContextRequestedEventArgs args) =>
        Show(menu, grid, Place(grid, args));

    // Read while the request is raised, for a menu built after an await.
    public static FlyoutShowOptions? Place(DataGridView grid, ContextRequestedEventArgs args)
    {
        if (args.TryGetPosition(grid, out var point))
        {
            return new FlyoutShowOptions { Position = point };
        }

        return grid.FocusedCellMenuPoint() is { } cell ? new FlyoutShowOptions { Position = cell } : null;
    }

    public static void Show(MenuFlyout menu, DataGridView grid, FlyoutShowOptions? options)
    {
        if (options is not null)
        {
            menu.ShowAt(grid, options);
        }
        else
        {
            menu.ShowAt(grid);
        }
    }
}
