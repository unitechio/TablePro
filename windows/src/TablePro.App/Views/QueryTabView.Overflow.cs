using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using TablePro.App.Services;
using Windows.System;

namespace TablePro.App.Views;

// A narrow console toolbar moves its lowest-priority tools into an overflow menu instead of
// cutting them off, as DataGrip's does. The menu keeps each tool's label, icon, enabled state
// and shortcut text, and runs the same handler the tool itself runs.
public sealed partial class QueryTabView
{
    // One toolbar tool: where it sits, how long it stays on the bar, and what its menu row runs.
    // A separator has no action and leaves first.
    private sealed record ToolbarTool(
        FrameworkElement Element,
        int Priority,
        string? Action,
        Func<Task>? Run);

    private List<ToolbarTool>? _toolbarTools;
    private readonly Dictionary<FrameworkElement, bool> _toolIntended = [];
    private readonly Dictionary<FrameworkElement, double> _toolWidths = [];
    private List<ToolbarTool> _overflowTools = [];

    private void InitializeToolbarOverflow()
    {
        ToolbarTool Tool(AppBarButton button, int priority, string? action, Func<Task>? run) =>
            new(button, priority, action, run);
        Task Done(Action act)
        {
            act();
            return Task.CompletedTask;
        }

        _toolbarTools =
        [
            Tool(RunButton, 100, "executeAllStatements", () => Done(Run)),
            Tool(DebugButton, 30, null, null),
            Tool(ExplainButton, 65, null, () => Done(() => OnExplain(ExplainButton, new RoutedEventArgs()))),
            Tool(StopButton, 90, "cancelQuery", () => Done(Stop)),
            new(ToolSeparator1, 10, null, null),
            Tool(HistoryToolbarButton, 50, "toggleHistory",
                () => Done(() => HistoryRequested?.Invoke(this, EventArgs.Empty))),
            Tool(ConsoleSettingsButton, 45, "showSettings",
                () => Done(() => SettingsRequested?.Invoke(this, EventArgs.Empty))),
            new(ToolSeparator2, 10, null, null),
            Tool(TxButton, 95, null, () => Done(() => OnTx(TxButton, new RoutedEventArgs()))),
            Tool(CommitToolbarButton, 94, null, CommitTransactionAsync),
            Tool(RollbackToolbarButton, 93, null, RollBackTransactionAsync),
            new(ToolSeparator3, 10, null, null),
            Tool(FormatQueryButton, 70, "formatQuery", async () =>
            {
                SqlText.Focus(FocusState.Programmatic);
                await SqlText.FormatAsync().ConfigureAwait(true);
            }),
            new(ToolSeparator4, 10, null, null),
            Tool(ExportButton, 60, "exportResults",
                () => Done(() => ExportRequested?.Invoke(this, EventArgs.Empty))),
            Tool(NewConsoleButton, 55, null,
                () => Done(() => NewConsoleRequested?.Invoke(this, EventArgs.Empty))),
            Tool(ServicesButton, 35, null,
                () => Done(() => ServicesRequested?.Invoke(this, EventArgs.Empty))),
            new(EditSeparator, 10, null, null),
            Tool(AddRowButton, 85, "addRow", () => Done(AddRow)),
            Tool(DuplicateRowButton, 80, "duplicateRow", () => Done(DuplicateRows)),
            Tool(DeleteRowsButton, 84, null, () => Done(DeleteRows)),
            Tool(SaveChangesButton, 88, "saveChanges", () => _model.SaveRowsAsync()),
            Tool(DiscardChangesButton, 82, "discardChanges", () => _model.DiscardRowsAsync()),
            Tool(PreviewSqlButton, 75, "previewSQL", () => _model.PreviewRowsAsync()),
            Tool(PlaygroundButton, 40, null,
                () => Done(() => OnPlayground(PlaygroundButton, new RoutedEventArgs()))),
            Tool(DatabaseButton, 92, null,
                () => Done(() => OnDatabase(DatabaseButton, new RoutedEventArgs()))),
        ];
        foreach (var tool in _toolbarTools)
        {
            _toolIntended.TryAdd(tool.Element, tool.Element.Visibility == Visibility.Visible);
        }

        UpdateToolbarOverflow();
    }

    // The keys DataGrip binds that the preset cannot carry on Windows: Ctrl+Alt reads as AltGr,
    // so the keymap refuses Ctrl+Alt+L, and Alt+Insert is the grid's add-row key there.
    // The preset's own keys (Ctrl+Enter, Ctrl+Shift+Enter, Ctrl+F, F5, Ctrl+Z) already run
    // through the menus and the editor; these two sit on the tab so they work in either focus.
    private void InitializeDataGripKeys()
    {
        var format = new KeyboardAccelerator
        {
            Key = VirtualKey.L,
            Modifiers = VirtualKeyModifiers.Control | VirtualKeyModifiers.Menu,
        };
        format.Invoked += async (_, args) =>
        {
            args.Handled = true;
            SqlText.Focus(FocusState.Programmatic);
            await SqlText.FormatAsync().ConfigureAwait(true);
        };
        KeyboardAccelerators.Add(format);
        var insert = new KeyboardAccelerator
        {
            Key = VirtualKey.Insert,
            Modifiers = VirtualKeyModifiers.Menu,
        };
        insert.Invoked += (_, args) =>
        {
            args.Handled = true;
            // In an editable result Alt+Insert adds a row, as DataGrip's grid does; elsewhere
            // it opens a new console, the Generate/New action a console can really run.
            if (_model.EditsResult && CanAddRow)
            {
                AddRow();
            }
            else
            {
                NewConsoleRequested?.Invoke(this, EventArgs.Empty);
            }
        };
        KeyboardAccelerators.Add(insert);
        KeyboardAcceleratorPlacementMode = KeyboardAcceleratorPlacementMode.Hidden;
    }

    // Whether a tool belongs on the bar at all, apart from the overflow hiding it for width.
    private void SetToolIntended(FrameworkElement element, bool intended)
    {
        _toolIntended[element] = intended;
        if (!intended)
        {
            element.Visibility = Visibility.Collapsed;
        }
    }

    private void OnCommandsSizeChanged(object sender, SizeChangedEventArgs e) => UpdateToolbarOverflow();

    private void UpdateToolbarOverflow()
    {
        if (_toolbarTools is null || Commands.ActualWidth <= 0)
        {
            return;
        }

        var intended = _toolbarTools
            .Where(tool => _toolIntended.GetValueOrDefault(tool.Element, true))
            .ToList();
        foreach (var tool in intended.Where(tool => tool.Element.Visibility == Visibility.Visible))
        {
            tool.Element.Measure(new Windows.Foundation.Size(double.PositiveInfinity, 32));
            if (tool.Element.DesiredSize.Width > 0)
            {
                _toolWidths[tool.Element] = tool.Element.DesiredSize.Width;
            }
        }

        double WidthOf(ToolbarTool tool) => _toolWidths.GetValueOrDefault(tool.Element, 30) + 2;
        // The status text truncates first, as DataGrip's does; it keeps a readable share.
        StatusPanel.Measure(new Windows.Foundation.Size(double.PositiveInfinity, 32));
        var reserve = Math.Min(180, StatusPanel.DesiredSize.Width);
        var available = Commands.ActualWidth - 8 - reserve;
        var total = intended.Sum(WidthOf);
        var hidden = new List<ToolbarTool>();
        if (total > available)
        {
            // Room for the overflow button itself once anything waits in it.
            available -= 30;
            foreach (var tool in intended.OrderBy(tool => tool.Priority))
            {
                if (total <= available)
                {
                    break;
                }

                hidden.Add(tool);
                total -= WidthOf(tool);
            }
        }

        _overflowTools = hidden.Where(tool => tool.Run is not null).ToList();
        foreach (var tool in _toolbarTools)
        {
            tool.Element.Visibility = _toolIntended.GetValueOrDefault(tool.Element, true)
                && !hidden.Contains(tool)
                ? Visibility.Visible
                : Visibility.Collapsed;
        }

        ToolbarOverflowButton.Visibility = _overflowTools.Count > 0
            ? Visibility.Visible
            : Visibility.Collapsed;
    }

    private void OnToolbarOverflow(object sender, RoutedEventArgs e)
    {
        var menu = new MenuFlyout { Placement = FlyoutPlacementMode.BottomEdgeAlignedRight };
        foreach (var tool in _overflowTools)
        {
            if (tool.Element is not AppBarButton button || tool.Run is not { } run)
            {
                continue;
            }

            var item = new MenuFlyoutItem
            {
                Text = button.Label,
                Icon = CopyIcon(button.Icon),
                IsEnabled = button.IsEnabled,
            };
            if (tool.Action is { } action)
            {
                var keys = DisplaySettings.KeyLabel(action);
                if (keys.Trim().Length > 0)
                {
                    item.KeyboardAcceleratorTextOverride = keys;
                }
            }

            AutomationProperties.SetAutomationId(
                item, AutomationProperties.GetAutomationId(button) + "Overflow");
            item.Click += async (_, _) => await run().ConfigureAwait(true);
            menu.Items.Add(item);
        }

        menu.ShowAt(ToolbarOverflowButton);
    }

    // A menu row cannot borrow the button's icon element, which stays parented to the button.
    private static IconElement? CopyIcon(IconElement? icon) => icon switch
    {
        SymbolIcon symbol => new SymbolIcon(symbol.Symbol),
        FontIcon font => new FontIcon { Glyph = font.Glyph, FontFamily = font.FontFamily },
        _ => null,
    };
}
