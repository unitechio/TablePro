using System.Globalization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using TablePro.App.Model;
using TablePro.App.Services;

namespace TablePro.App.Views;

// A narrow result bar moves its view tools into an overflow menu instead of cutting them off,
// as DataGrip's does; the rows readout truncates before a tool leaves. The Output header also
// badges how many statements failed, which the list's red glyphs alone do not count.
public sealed partial class ResultsPane
{
    private sealed record ResultTool(FrameworkElement Element, int Priority, Action Run, bool Toggle);

    private List<ResultTool>? _resultTools;
    private readonly Dictionary<FrameworkElement, bool> _resultToolIntended = [];
    private readonly Dictionary<FrameworkElement, double> _resultToolWidths = [];
    private List<ResultTool> _resultOverflowTools = [];

    private void InitializeResultOverflow()
    {
        _resultTools =
        [
            new(ScriptListButton, 60, () =>
            {
                ScriptListButton.IsChecked = ScriptListButton.IsChecked != true;
                SetScriptListShown(ScriptListButton.IsChecked == true);
            }, Toggle: true),
            new(TransposeButton, 50, () =>
            {
                TransposeButton.IsChecked = TransposeButton.IsChecked != true;
                SetTransposed(TransposeButton.IsChecked == true);
            }, Toggle: true),
            new(RecordButton, 40, () => _ = ShowRecordAsync(), Toggle: false),
            new(ValueButton, 30, () => _ = ViewValueAsync(), Toggle: false),
            new(AggregateButton, 20, () => _ = ShowAggregateAsync(), Toggle: false),
        ];
        foreach (var tool in _resultTools)
        {
            _resultToolIntended.TryAdd(tool.Element, tool.Element.Visibility == Visibility.Visible);
        }
    }

    // Whether a tool belongs on the bar at all, apart from the overflow hiding it for width.
    private void SetResultToolIntended(FrameworkElement element, bool intended)
    {
        _resultToolIntended[element] = intended;
        if (!intended)
        {
            element.Visibility = Visibility.Collapsed;
        }

        UpdateResultOverflow();
    }

    private void OnBottomBarSizeChanged(object sender, SizeChangedEventArgs e) => UpdateResultOverflow();

    private void UpdateResultOverflow()
    {
        if (_resultTools is null || BottomBar.ActualWidth <= 0
            || BottomBar.Visibility != Visibility.Visible)
        {
            return;
        }

        var intended = _resultTools
            .Where(tool => _resultToolIntended.GetValueOrDefault(tool.Element, true))
            .ToList();
        foreach (var tool in intended.Where(tool => tool.Element.Visibility == Visibility.Visible))
        {
            tool.Element.Measure(new Windows.Foundation.Size(double.PositiveInfinity, 32));
            if (tool.Element.DesiredSize.Width > 0)
            {
                _resultToolWidths[tool.Element] = tool.Element.DesiredSize.Width;
            }
        }

        double WidthOf(ResultTool tool) => _resultToolWidths.GetValueOrDefault(tool.Element, 64) + 2;
        ResultModesBar.Measure(new Windows.Foundation.Size(double.PositiveInfinity, 32));
        SummaryButton.Measure(new Windows.Foundation.Size(double.PositiveInfinity, 32));
        var summary = SummaryButton.Visibility == Visibility.Visible
            ? SummaryButton.DesiredSize.Width
            : 0;
        // The rows readout keeps a readable share and truncates past it.
        var available = BottomBar.ActualWidth - 12 - ResultModesBar.DesiredSize.Width - summary - 90;
        var total = intended.Sum(WidthOf);
        var hidden = new List<ResultTool>();
        if (total > available)
        {
            available -= 32;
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

        _resultOverflowTools = hidden;
        foreach (var tool in _resultTools)
        {
            tool.Element.Visibility = _resultToolIntended.GetValueOrDefault(tool.Element, true)
                && !hidden.Contains(tool)
                ? Visibility.Visible
                : Visibility.Collapsed;
        }

        ResultOverflowButton.Visibility = hidden.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnResultOverflow(object sender, RoutedEventArgs e)
    {
        var menu = new MenuFlyout { Placement = FlyoutPlacementMode.TopEdgeAlignedRight };
        foreach (var tool in _resultOverflowTools)
        {
            var button = (ButtonBase)tool.Element;
            MenuFlyoutItem item = tool.Toggle
                ? new ToggleMenuFlyoutItem
                {
                    Text = button.Content?.ToString() ?? string.Empty,
                    IsChecked = (button as ToggleButton)?.IsChecked == true,
                    IsEnabled = button.IsEnabled,
                }
                : new MenuFlyoutItem
                {
                    Text = button.Content?.ToString() ?? string.Empty,
                    IsEnabled = button.IsEnabled,
                };
            AutomationProperties.SetAutomationId(
                item, AutomationProperties.GetAutomationId(button) + "Overflow");
            item.Click += (_, _) => tool.Run();
            menu.Items.Add(item);
        }

        menu.ShowAt(ResultOverflowButton);
    }

    // The failed and timed-out lines of the script the Output list shows, counted on its header.
    private void UpdateScriptErrorBadge()
    {
        var failed = _log?.Lines.Count(line =>
            line.Kind is ScriptLineKind.Failed or ScriptLineKind.TimedOut) ?? 0;
        ScriptErrorBadge.Visibility = failed > 0 ? Visibility.Visible : Visibility.Collapsed;
        if (failed > 0)
        {
            ScriptErrorBadgeText.Text = failed.ToString(CultureInfo.CurrentCulture);
            AutomationProperties.SetName(
                ScriptErrorBadge, Strings.Plural("ScriptErrorBadgeName", failed, failed));
        }
    }
}
