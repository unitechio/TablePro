using Microsoft.UI.Xaml;
using TablePro.Editor.Model;
using TablePro.Graphics;
using TerraFX.Interop.DirectX;
using Windows.UI;
using Windows.UI.ViewManagement;

namespace TablePro.Editor.Rendering;

// In high contrast the system colors take over and syntax colors step aside, a color scheme with them.
internal sealed class Palette
{
    public Color Background { get; private init; }

    public Color Text { get; private init; }

    public Color LineNumber { get; private init; }

    public Color CurrentLine { get; private init; }

    public Color CurrentStatement { get; private init; }

    public Color BracketFill { get; private init; }

    public Color BracketBorder { get; private init; }

    public Color FoldChip { get; private init; }

    public Color Selection { get; private init; }

    // Set only in high contrast, where selected text takes the system's highlight text color.
    public Color? SelectionText { get; private init; }

    public Color Caret { get; private init; }

    public Color FindMatch { get; private init; }

    // The gutter's execution check and diagnostic badge and squiggle.
    public Color Success { get; private init; }

    public Color Error { get; private init; }

    public Color Warning { get; private init; }

    public bool HighContrast { get; private init; }

    public bool Dark { get; private init; }

    // Indexed by TablePro.Interop.SyntaxKind.
    public Color?[] Syntax { get; private init; } = [];

    // Next to the fields, so a new color is compared too: a tab shown again rebuilds its brushes only when one changed.
    public bool SameAs(Palette other) =>
        other.HighContrast == HighContrast && other.Dark == Dark && other.Background == Background && other.Text == Text
        && other.LineNumber == LineNumber && other.CurrentLine == CurrentLine && other.Selection == Selection
        && other.SelectionText == SelectionText && other.Caret == Caret && other.FindMatch == FindMatch
        && other.CurrentStatement == CurrentStatement && other.BracketFill == BracketFill
        && other.BracketBorder == BracketBorder && other.FoldChip == FoldChip && other.Success == Success
        && other.Error == Error && other.Warning == Warning && other.Syntax.SequenceEqual(Syntax);

    // The scheme is the one picked for the theme's appearance; null draws the Windows colors.
    public static Palette Resolve(ElementTheme theme, ColorScheme? scheme = null)
    {
        var highContrast = new AccessibilitySettings().HighContrast;
        if (highContrast)
        {
            var window = SystemColor("SystemColorWindowColor", SystemFallbacks.Black);
            var text = SystemColor("SystemColorWindowTextColor", SystemFallbacks.White);
            return new Palette
            {
                HighContrast = true,
                Background = window,
                Text = text,
                LineNumber = SystemColor("SystemColorGrayTextColor", text),
                CurrentLine = window,
                Selection = SystemColor("SystemColorHighlightColor", SystemFallbacks.Highlight),
                SelectionText = SystemColor("SystemColorHighlightTextColor", SystemFallbacks.Black),
                Caret = text,
                FindMatch = SystemColor("SystemColorHotlightColor", SystemFallbacks.Hotlight),
                CurrentStatement = window,
                BracketFill = window,
                BracketBorder = text,
                FoldChip = window,
                Success = text,
                Error = text,
                Warning = text,
                Syntax = new Color?[8],
            };
        }
        if (scheme is not null)
        {
            return FromScheme(scheme);
        }
        var dark = theme == ElementTheme.Dark;
        var accent = ThemeColor("SystemAccentColor", theme, SystemFallbacks.Accent);
        return new Palette
        {
            Dark = dark,
            // What a focused TextBox sits on: white in light, the darker secondary fill in dark.
            Background = dark
                ? ThemeColor("SolidBackgroundFillColorSecondary", theme, SystemFallbacks.BackgroundSecondaryDark)
                : ThemeColor("SolidBackgroundFillColorQuarternary", theme, SystemFallbacks.White),
            Text = ThemeColor("TextFillColorPrimary", theme, dark ? SystemFallbacks.White : SystemFallbacks.TextLight),
            LineNumber = ThemeColor("TextFillColorTertiary", theme, dark ? SystemFallbacks.TextTertiaryDark : SystemFallbacks.TextTertiaryLight),
            CurrentLine = ThemeColor("SubtleFillColorSecondary", theme, dark ? SystemFallbacks.SubtleFillDark : SystemFallbacks.SubtleFillLight),
            Selection = DesignTokens.WithAlpha(accent, dark ? (byte)0x70 : (byte)0x55),
            Caret = ThemeColor("TextFillColorPrimary", theme, dark ? SystemFallbacks.White : SystemFallbacks.TextLight),
            FindMatch = dark ? DesignTokens.EditorFindMatchDark : DesignTokens.EditorFindMatchLight,
            // About the macOS quinary label: a wash that reads as a band and never as a selection.
            CurrentStatement = dark ? SystemFallbacks.StatementBandDark : SystemFallbacks.StatementBandLight,
            BracketFill = DesignTokens.WithAlpha(accent, 0x30),
            BracketBorder = ThemeColor("TextFillColorTertiary", theme, dark ? SystemFallbacks.TextTertiaryDark : SystemFallbacks.TextTertiaryLight),
            FoldChip = ThemeColor("SubtleFillColorTertiary", theme, dark ? SystemFallbacks.FoldChipDark : SystemFallbacks.FoldChipLight),
            Success = dark ? DesignTokens.Green : ThemeColor("SystemFillColorSuccess", theme, SystemFallbacks.SuccessLight),
            Error = dark ? DesignTokens.Red : ThemeColor("SystemFillColorCritical", theme, SystemFallbacks.CriticalLight),
            Warning = dark ? DesignTokens.Pending : ThemeColor("SystemFillColorCaution", theme, SystemFallbacks.CautionLight),
            Syntax = dark ? DesignTokens.SyntaxFallbackDark : DesignTokens.SyntaxFallbackLight,
        };
    }

    // Its own colors throughout, so text never sits on a background of the Windows theme's.
    private static Palette FromScheme(ColorScheme scheme)
    {
        // The generated scheme table still names the old selection, so DataGrip Dark reads DesignTokens until it is regenerated.
        var dataGrip = scheme.Id == "tablepro.datagrip-dark";
        var lineNumber = dataGrip ? DesignTokens.TextSecondary : Colors(scheme.LineNumber);
        var selection = dataGrip ? DesignTokens.Selection : Colors(scheme.Selection);
        return new Palette
        {
            Dark = scheme.IsDark,
            Background = dataGrip ? DesignTokens.Background : Colors(scheme.Background),
            Text = dataGrip ? DesignTokens.SyntaxIdentifier : Colors(scheme.Text),
            LineNumber = lineNumber,
            CurrentLine = dataGrip ? DesignTokens.RowAlternate : Colors(scheme.CurrentLine),
            Selection = selection,
            Caret = dataGrip ? DesignTokens.SyntaxIdentifier : Colors(scheme.Cursor),
            FindMatch = scheme.IsDark ? DesignTokens.EditorFindMatchDark : DesignTokens.EditorFindMatchLight,
            CurrentStatement = Colors(scheme.CurrentStatement),
            BracketFill = selection,
            BracketBorder = lineNumber,
            FoldChip = DesignTokens.WithAlpha(lineNumber, 0x30),
            Success = scheme.IsDark ? DesignTokens.Green : SystemFallbacks.SuccessLight,
            Error = scheme.IsDark ? DesignTokens.Red : SystemFallbacks.CriticalLight,
            Warning = scheme.IsDark ? DesignTokens.Pending : SystemFallbacks.CautionLight,
            // Names the user wrote, punctuation and quoted names read as text, as the macOS editor colors them.
            Syntax = dataGrip
                ? [null, DesignTokens.SyntaxKeyword, DesignTokens.SyntaxString, null, DesignTokens.SyntaxNumber,
                    DesignTokens.SyntaxComment, DesignTokens.SyntaxIdentifier, null]
                : [null, Colors(scheme.Keyword), Colors(scheme.StringLiteral), null, Colors(scheme.Number),
                    Colors(scheme.Comment), Colors(scheme.Operator), null],
        };
    }

    public static DXGI_RGBA ToD2D(Color color) => ThemeColors.ToD2D(color);

    private static Color Colors(uint argb) => ThemeColors.FromArgb(argb);

    private static Color SystemColor(string key, Color fallback) => ThemeColors.System(key, fallback);

    private static Color ThemeColor(string key, ElementTheme theme, Color fallback) => ThemeColors.Theme(key, theme, fallback);
}
