using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using TablePro.App.Services;
using TablePro.DataGrid.Model;
using Windows.ApplicationModel.DataTransfer;

namespace TablePro.App.Views;

// The result view's own actions, as a data tool's grid menu offers them: a record view, the
// selection's aggregate figures, a local filter and a transpose over the rows held, go to a row,
// the whole result to the clipboard and a column's documentation. A local filter or a transpose
// shows the base data through a view wrapper, so its rows are not the data's own places and the
// tab keeps edits off while one shows.
public sealed partial class ResultsPane
{
    private IGridData? _baseData;
    private int _baseFrozen;
    private int[]? _localRows;
    private bool _transposed;

    // After a local filter or transpose came or went, for the tab to keep edits off or on.
    internal event EventHandler? ViewTransformChanged;

    internal bool ViewTransformed => _localRows is not null || _transposed;

    internal bool LocalFilterActive => _localRows is not null;

    internal bool Transposed => _transposed;

    // The data edits are laid over, under any view wrapper the grid shows.
    internal EditedGridData? EditedData => _baseData as EditedGridData;

    // A local filter reads the rows held, so it waits for a finished set, as an export does.
    internal bool CanLocalFilter =>
        _baseData is { RowCount: > 0 } && !_transposed && ShownSet is { IsFinished: true };

    // A transposed column per row, so a page far past the largest preset stays untransposed.
    internal bool CanTranspose => _baseData is { RowCount: > 0 and <= 2000, ColumnCount: > 0 };

    // A new set shows as itself: a view of the set before would name rows it does not hold.
    private void BaseDataChanged(IGridData? data, int frozen)
    {
        _baseData = data;
        _baseFrozen = frozen;
        _localRows = null;
        _transposed = false;
        UpdateViewButtons();
    }

    internal void SetTransposed(bool transposed)
    {
        if (transposed == _transposed || (transposed && !CanTranspose))
        {
            UpdateViewButtons();
            return;
        }

        _transposed = transposed;
        ApplyView();
    }

    internal void ClearLocalFilter()
    {
        if (_localRows is null)
        {
            return;
        }

        _localRows = null;
        ApplyView();
    }

    // Only the rows whose cell in the focused column holds the focused cell's value, read locally.
    internal async Task LocalFilterByCellAsync()
    {
        if (!CanLocalFilter || _baseData is not { } data || !CanViewValue)
        {
            return;
        }

        var column = ResultGrid.FocusedColumn;
        var row = ResultGrid.FocusedRow;
        var rows = await Task.Run(() =>
        {
            using var reader = data.OpenReader();
            var block = new CellBlock();
            reader.Read(row, 1, column, 1, 8192, block);
            var wanted = block.Get(row, column);
            var wantedText = wanted.Text.ToString();
            var wantedNull = (wanted.State & CellState.Null) != 0;
            var matches = new List<int>();
            for (var first = 0; first < data.RowCount; first += 500)
            {
                var count = Math.Min(500, data.RowCount - first);
                reader.Read(first, count, column, 1, 8192, block);
                for (var at = first; at < first + block.RowCount; at++)
                {
                    var cell = block.Get(at, column);
                    var isNull = (cell.State & CellState.Null) != 0;
                    if (isNull == wantedNull && (isNull || cell.Text.ToString() == wantedText))
                    {
                        matches.Add(at);
                    }
                }
            }

            return matches.ToArray();
        }).ConfigureAwait(true);
        if (!ReferenceEquals(data, _baseData))
        {
            return;
        }

        _localRows = rows;
        ApplyView();
        ShowNotice(Strings.Plural("LocalFilterRows", rows.Length, rows.Length));
    }

    // Rows holding the typed text in any column, read locally over the rows held.
    internal async Task LocalFilterContainsAsync()
    {
        if (!CanLocalFilter || _baseData is not { } data || XamlRoot is null)
        {
            return;
        }

        var box = new TextBox { Header = Strings.Get("LocalFilterCaption") };
        AutomationProperties.SetAutomationId(box, "LocalFilterBox");
        var dialog = new ContentDialog
        {
            Title = Strings.Get("LocalFilterTitle"),
            Content = box,
            PrimaryButtonText = Strings.Get("LocalFilterAction"),
            CloseButtonText = Strings.Get("Cancel"),
            DefaultButton = ContentDialogButton.Primary,
        };
        if (await RowEditDialogs.ShowAsync(this, dialog).ConfigureAwait(true) != ContentDialogResult.Primary
            || string.IsNullOrWhiteSpace(box.Text)
            || !ReferenceEquals(data, _baseData))
        {
            return;
        }

        var needle = box.Text.Trim();
        var rows = await Task.Run(() =>
        {
            using var reader = data.OpenReader();
            var block = new CellBlock();
            var matches = new List<int>();
            for (var first = 0; first < data.RowCount; first += 500)
            {
                var count = Math.Min(500, data.RowCount - first);
                reader.Read(first, count, 0, data.ColumnCount, 8192, block);
                for (var at = first; at < first + block.RowCount; at++)
                {
                    for (var column = 0; column < data.ColumnCount; column++)
                    {
                        if (block.Get(at, column).Text.Contains(needle, StringComparison.OrdinalIgnoreCase))
                        {
                            matches.Add(at);
                            break;
                        }
                    }
                }
            }

            return matches.ToArray();
        }).ConfigureAwait(true);
        if (!ReferenceEquals(data, _baseData))
        {
            return;
        }

        _localRows = rows;
        ApplyView();
        ShowNotice(Strings.Plural("LocalFilterRows", rows.Length, rows.Length));
    }

    private void ApplyView()
    {
        if (_baseData is not { } data)
        {
            return;
        }

        IGridData shown = data;
        if (_localRows is { } rows)
        {
            shown = new RowFilteredGridData(shown, rows);
        }

        if (_transposed)
        {
            shown = new TransposedGridData(shown, Strings.Get("TransposeField"));
        }

        CloseFind(refocus: false);
        ResultGrid.ReplaceData(shown, null);
        ResultGrid.FrozenColumnCount = ViewTransformed ? 0 : _baseFrozen;
        ResultGrid.Sort = ViewTransformed ? GridSort.None : ToDisplay(_sort);
        if (ViewTransformed)
        {
            // Find and highlight tints name the set's own rows, which a view renumbers.
            DropTints();
        }
        else if (ShownSet is { } set)
        {
            ShowTints(set);
        }

        UpdateViewButtons();
        QueueSummary();
        ViewTransformChanged?.Invoke(this, EventArgs.Empty);
    }

    private void UpdateViewButtons()
    {
        TransposeButton.IsChecked = _transposed;
        TransposeButton.IsEnabled = CanTranspose || _transposed;
        RecordButton.IsEnabled = CanViewValue;
        ValueButton.IsEnabled = CanViewValue;
        AggregateButton.IsEnabled = ResultGrid.RowCount > 0;
    }

    // One row turned on its side: each field with its whole value, copyable as one record.
    internal async Task ShowRecordAsync()
    {
        if (!CanViewValue || ResultGrid.Data is not { } data || XamlRoot is null)
        {
            return;
        }

        var row = ResultGrid.FocusedRow;
        var fields = await Task.Run(() =>
        {
            using var reader = data.OpenReader();
            var block = new CellBlock();
            reader.Read(row, 1, 0, data.ColumnCount, 1, block);
            var read = new List<(string Name, string Value)>();
            for (var column = 0; column < data.ColumnCount; column++)
            {
                var state = block.Get(row, column).State;
                var value = (state & CellState.Null) != 0 ? Strings.Get("GridMenuNull")
                    : (state & CellState.Default) != 0 ? Strings.Get("GridDefaultText")
                    : reader.ReadWhole(row, column) ?? Strings.Get("GridMenuNull");
                read.Add((data.GetColumnName(column), value));
            }

            return read;
        }).ConfigureAwait(true);

        var list = new Grid { ColumnSpacing = 16, RowSpacing = 6 };
        list.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        list.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        foreach (var (name, value) in fields)
        {
            var at = list.RowDefinitions.Count;
            list.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
            var title = new TextBlock
            {
                Text = name,
                Style = (Style)Application.Current.Resources["SecondaryTextBlockStyle"],
                VerticalAlignment = VerticalAlignment.Top,
            };
            var shown = new TextBlock
            {
                Text = value,
                IsTextSelectionEnabled = true,
                TextWrapping = TextWrapping.Wrap,
            };
            AutomationProperties.SetAutomationId(shown, "RecordValue_" + name);
            Grid.SetRow(title, at);
            Grid.SetRow(shown, at);
            Grid.SetColumn(shown, 1);
            list.Children.Add(title);
            list.Children.Add(shown);
        }

        var dialog = new ContentDialog
        {
            Title = Strings.Format("RecordTitle", row + 1),
            Content = new ScrollViewer
            {
                Content = list,
                MaxHeight = 520,
                MinWidth = 520,
                VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            },
            PrimaryButtonText = Strings.Get("RecordCopy"),
            CloseButtonText = Strings.Get("Close"),
        };
        dialog.PrimaryButtonClick += (_, args) =>
        {
            // Copying keeps the record open, as the summary's copy buttons do.
            args.Cancel = true;
            CopyText(string.Join("\r\n", fields.Select(field => $"{field.Name}\t{field.Value}")));
        };
        await RowEditDialogs.ShowAsync(this, dialog).ConfigureAwait(true);
    }

    internal enum Aggregate
    {
        Sum,
        Average,
        Count,
        Minimum,
        Maximum,
    }

    // The selection's figures in full, as the status bar's summary flyout shows them.
    internal async Task ShowAggregateAsync()
    {
        if (await ComputeSummaryAsync().ConfigureAwait(true) is { } summary)
        {
            ShowSummary(summary);
            SummaryFlyout.ShowAt(SummaryButton);
        }
    }

    internal async Task CopyAggregateAsync(Aggregate aggregate)
    {
        if (await ComputeSummaryAsync().ConfigureAwait(true) is not { } summary)
        {
            return;
        }

        var value = aggregate switch
        {
            Aggregate.Sum => Figure(summary.Sum),
            Aggregate.Average => Figure(summary.Average),
            Aggregate.Minimum => Figure(summary.Minimum),
            Aggregate.Maximum => Figure(summary.Maximum),
            _ => Number(summary.Values),
        };
        if (value.Length == 0)
        {
            ShowNotice(Strings.Get("AggregateNoNumbers"));
            return;
        }

        CopyText(value);
    }

    private async Task<SelectionSummary?> ComputeSummaryAsync()
    {
        if (ResultGrid.Data is not { } data || ResultGrid.RowCount == 0)
        {
            return null;
        }

        var range = ResultGrid.SelectionRange;
        if (range.IsEmpty)
        {
            range = new CellRange(ResultGrid.FocusedRow, ResultGrid.FocusedColumn,
                ResultGrid.FocusedRow, ResultGrid.FocusedColumn);
        }

        var rules = Rules(data);
        return await Task.Run(() =>
        {
            using var reader = data.OpenReader();
            return SelectionSummaries.Summarize(reader, range, rules);
        }).ConfigureAwait(true);
    }

    internal void GoToRow()
    {
        if (ResultGrid.RowCount == 0)
        {
            return;
        }

        var request = new NumberRequest(
            Strings.Get("GoToRowCaption"),
            ResultGrid.FocusedRow + 1,
            ResultGrid.RowCount,
            Strings.Get("GoToRowAction"),
            "GoToRowBox",
            "GoToRowGo");
        NumberFlyout.Create(request, number =>
        {
            var row = (int)Math.Clamp(number - 1, 0, ResultGrid.RowCount - 1);
            var column = Math.Max(0, ResultGrid.FocusedColumn);
            ResultGrid.FocusCell(row, column);
            ResultGrid.ScrollIntoView(row, column);
            ResultGrid.Focus(FocusState.Programmatic);
        }).ShowAt(ResultGrid);
    }

    // Every row shown, with its headers, as one paste-ready table.
    internal async Task ExportToClipboardAsync()
    {
        if (ResultGrid.RowCount == 0)
        {
            return;
        }

        ResultGrid.SelectAll();
        await ResultGrid.CopySelectionAsync(withHeaders: true).ConfigureAwait(true);
    }

    // The focused column's name and type, with every column the result holds under it.
    internal async Task ShowColumnInfoAsync()
    {
        if (Columns.Count == 0 || XamlRoot is null)
        {
            return;
        }

        var source = Math.Clamp(DataColumn(ResultGrid.FocusedColumn), 0, Columns.Count - 1);
        var lines = Columns.Select((column, at) =>
            Strings.Format("ColumnInfoLine", at == source ? "›" : " ", column.Name, column.TypeName));
        var dialog = new ContentDialog
        {
            Title = Strings.Format("ColumnInfoTitle", Columns[source].Name),
            Content = new ScrollViewer
            {
                Content = new TextBlock
                {
                    Text = string.Join("\n", lines),
                    IsTextSelectionEnabled = true,
                    FontFamily = new Microsoft.UI.Xaml.Media.FontFamily("Cascadia Mono, Consolas, Courier New"),
                },
                MaxHeight = 520,
                MinWidth = 420,
                VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            },
            CloseButtonText = Strings.Get("Close"),
        };
        await RowEditDialogs.ShowAsync(this, dialog).ConfigureAwait(true);
    }

    internal static void CopyText(string text)
    {
        var package = new DataPackage();
        package.SetText(text);
        try
        {
            Clipboard.SetContent(package);
            Clipboard.Flush();
        }
        catch (System.Runtime.InteropServices.COMException)
        {
            // Another program holds the clipboard open; copying again works once it lets go.
        }
    }

    private void OnTransposeToggled(object sender, RoutedEventArgs e) =>
        SetTransposed(TransposeButton.IsChecked == true);

    private async void OnRecordView(object sender, RoutedEventArgs e) =>
        await ShowRecordAsync().ConfigureAwait(true);

    private async void OnValueView(object sender, RoutedEventArgs e) =>
        await ViewValueAsync().ConfigureAwait(true);

    private async void OnAggregateView(object sender, RoutedEventArgs e) =>
        await ShowAggregateAsync().ConfigureAwait(true);
}
