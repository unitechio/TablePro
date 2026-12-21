using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using Windows.UI.ViewManagement;

namespace TablePro.Graphics;

// DataGrip's overlay scrollbar, shared by the grid and the editor because WinUI's ScrollBar cannot be made
// this thin without a template that breaks on the next SDK: an 8px thumb on a transparent track, 12px under
// the pointer, no arrows, and hidden a second after the last scroll, hover or drag. It floats over the
// content, so showing it never moves a row; the host owns the offset and this only reports where a drag or
// a track click asks to go.
internal sealed partial class OverlayScrollBar : UserControl
{
    private const double MinimumThumbLength = 24;

    private readonly Canvas _track = new();
    private readonly Border _thumb = new() { IsHitTestVisible = false, CornerRadius = new CornerRadius(4) };
    private readonly SolidColorBrush _thumbBrush = new();
    private readonly DispatcherTimer _hideTimer = new() { Interval = TimeSpan.FromSeconds(DesignTokens.ScrollBarAutoHideSeconds) };
    private bool _hovering;
    private bool _dragging;
    private double _dragStart;
    private double _dragValue;

    public OverlayScrollBar(Orientation orientation)
    {
        Orientation = orientation;
        _thumb.Background = _thumbBrush;
        _track.Children.Add(_thumb);
        _track.Background = new SolidColorBrush(DesignTokens.Transparent);
        Content = _track;
        IsTabStop = false;
        Opacity = 0;
        Visibility = Visibility.Collapsed;
        if (orientation == Orientation.Vertical)
        {
            Width = DesignTokens.ScrollBarHoverWidth;
            HorizontalAlignment = HorizontalAlignment.Right;
            VerticalAlignment = VerticalAlignment.Stretch;
        }
        else
        {
            Height = DesignTokens.ScrollBarHoverWidth;
            HorizontalAlignment = HorizontalAlignment.Stretch;
            VerticalAlignment = VerticalAlignment.Bottom;
        }
        PointerEntered += (_, _) =>
        {
            _hovering = true;
            Show();
            PositionThumb();
        };
        PointerExited += (_, _) =>
        {
            _hovering = false;
            PositionThumb();
            RestartHideTimer();
        };
        PointerPressed += OnPointerPressed;
        PointerMoved += OnPointerMoved;
        PointerReleased += (_, e) => EndDrag(e);
        PointerCaptureLost += (_, _) => EndDrag(null);
        SizeChanged += (_, _) => PositionThumb();
        ActualThemeChanged += (_, _) => ApplyTheme();
        _hideTimer.Tick += (_, _) =>
        {
            _hideTimer.Stop();
            if (!_hovering && !_dragging)
            {
                Opacity = 0;
            }
        };
        ApplyTheme();
    }

    public Orientation Orientation { get; }

    // The furthest the host can scroll; zero or less hides the bar for good, as nothing can move.
    public double Maximum { get; private set; }

    public double ViewportSize { get; private set; }

    public double Value { get; private set; }

    // A track click pages by this much, toward the click.
    public double LargeChange { get; set; }

    // A drag or a track click asked for this offset; syncing through SetRange never raises it.
    public event EventHandler<double>? Scrolled;

    public bool IsScrollable => Maximum > 0;

    // The host's offset, extent and viewport, after any scroll however it happened.
    public void SetRange(double maximum, double viewportSize, double value)
    {
        Maximum = Math.Max(0, maximum);
        ViewportSize = Math.Max(0, viewportSize);
        Value = Math.Clamp(value, 0, Maximum);
        Visibility = IsScrollable ? Visibility.Visible : Visibility.Collapsed;
        PositionThumb();
    }

    // Scrolling activity of any kind: the bar shows, then hides a second after the last of it.
    public void Show()
    {
        if (!IsScrollable)
        {
            return;
        }
        Opacity = 1;
        RestartHideTimer();
    }

    private double TrackLength => Orientation == Orientation.Vertical ? ActualHeight : ActualWidth;

    private double ThumbLength
    {
        get
        {
            var track = TrackLength;
            if (track <= 0 || Maximum <= 0)
            {
                return 0;
            }
            var share = ViewportSize / (ViewportSize + Maximum);
            return Math.Clamp(track * share, Math.Min(MinimumThumbLength, track), track);
        }
    }

    private double ThumbOffset
    {
        get
        {
            var travel = TrackLength - ThumbLength;
            return Maximum <= 0 || travel <= 0 ? 0 : travel * Value / Maximum;
        }
    }

    private void PositionThumb()
    {
        var thickness = _hovering || _dragging ? DesignTokens.ScrollBarHoverWidth : DesignTokens.ScrollBarWidth;
        var length = ThumbLength;
        var offset = ThumbOffset;
        if (Orientation == Orientation.Vertical)
        {
            _thumb.Width = thickness;
            _thumb.Height = length;
            Canvas.SetLeft(_thumb, DesignTokens.ScrollBarHoverWidth - thickness);
            Canvas.SetTop(_thumb, offset);
        }
        else
        {
            _thumb.Width = length;
            _thumb.Height = thickness;
            Canvas.SetLeft(_thumb, offset);
            Canvas.SetTop(_thumb, DesignTokens.ScrollBarHoverWidth - thickness);
        }
        _thumbBrush.Color = ThumbColor();
    }

    private Windows.UI.Color ThumbColor()
    {
        if (new AccessibilitySettings().HighContrast)
        {
            return ThemeColors.System("SystemColorWindowTextColor", SystemFallbacks.White);
        }
        var dark = ActualTheme == ElementTheme.Dark;
        return (_hovering || _dragging, dark) switch
        {
            (true, true) => DesignTokens.ScrollThumbHover,
            (false, true) => DesignTokens.ScrollThumb,
            (true, false) => DesignTokens.ScrollThumbHoverLight,
            (false, false) => DesignTokens.ScrollThumbLight,
        };
    }

    private void ApplyTheme() => PositionThumb();

    private void RestartHideTimer()
    {
        _hideTimer.Stop();
        if (!_hovering && !_dragging)
        {
            _hideTimer.Start();
        }
    }

    private double Along(Point point) => Orientation == Orientation.Vertical ? point.Y : point.X;

    private void OnPointerPressed(object sender, PointerRoutedEventArgs e)
    {
        var point = e.GetCurrentPoint(this);
        if (!point.Properties.IsLeftButtonPressed || !IsScrollable)
        {
            return;
        }
        Show();
        var at = Along(point.Position);
        var offset = ThumbOffset;
        if (at >= offset && at <= offset + ThumbLength)
        {
            _dragging = true;
            _dragStart = at;
            _dragValue = Value;
            CapturePointer(e.Pointer);
            PositionThumb();
        }
        else
        {
            var page = LargeChange > 0 ? LargeChange : ViewportSize;
            Ask(Value + (at < offset ? -page : page));
        }
        e.Handled = true;
    }

    private void OnPointerMoved(object sender, PointerRoutedEventArgs e)
    {
        if (!_dragging)
        {
            return;
        }
        var travel = TrackLength - ThumbLength;
        if (travel <= 0)
        {
            return;
        }
        var delta = Along(e.GetCurrentPoint(this).Position) - _dragStart;
        Ask(_dragValue + delta / travel * Maximum);
        e.Handled = true;
    }

    private void EndDrag(PointerRoutedEventArgs? e)
    {
        if (!_dragging)
        {
            return;
        }
        _dragging = false;
        if (e is not null)
        {
            ReleasePointerCapture(e.Pointer);
            e.Handled = true;
        }
        PositionThumb();
        RestartHideTimer();
    }

    private void Ask(double value)
    {
        Value = Math.Clamp(value, 0, Maximum);
        PositionThumb();
        Scrolled?.Invoke(this, Value);
    }
}
