using Microsoft.UI.Xaml;
using TablePro.Graphics;
using Windows.UI;
using Windows.UI.ViewManagement;

namespace TablePro.DataGrid;

// In high contrast the system colors take over and selected text takes the highlight text color, as list items do.
internal sealed record GridColors
{
    public Color Background { get; init; }

    public Color Text { get; init; }

    public Color Placeholder { get; init; }

    public Color CutMark { get; init; }

    public Color RowNumber { get; init; }

    public Color Divider { get; init; }

    public Color FrozenEdge { get; init; }

    public Color HeaderBackground { get; init; }

    public Color HeaderHover { get; init; }

    public Color HeaderPressed { get; init; }

    public Color HeaderText { get; init; }

    public Color Selection { get; init; }

    public Color SelectedText { get; init; }

    public Color Focus { get; init; }

    public Color DefaultValue { get; init; }

    public Color DeletedText { get; init; }

    public Color ModifiedFill { get; init; }

    public Color InsertedFill { get; init; }

    public Color DeletedFill { get; init; }

    // One wash per highlight colour, in HighlightColor's order.
    public IReadOnlyList<Color> Highlights { get; init; } = [];

    public Color FindMatch { get; init; }

    public Color FindCurrent { get; init; }

    // Every other row's fill when Settings shows alternate rows, under the selection box and cell tints.
    public Color Stripe { get; init; }

    public bool HighContrast { get; init; }

    public static GridColors Resolve(ElementTheme theme)
    {
        if (new AccessibilitySettings().HighContrast)
        {
            var window = ThemeColors.System("SystemColorWindowColor", SystemFallbacks.Black);
            var windowText = ThemeColors.System("SystemColorWindowTextColor", SystemFallbacks.White);
            var gray = ThemeColors.System("SystemColorGrayTextColor", windowText);
            var highlight = ThemeColors.System("SystemColorHighlightColor", SystemFallbacks.Highlight);
            return new GridColors
            {
                HighContrast = true,
                Background = window,
                Text = windowText,
                Placeholder = gray,
                CutMark = gray,
                RowNumber = windowText,
                Divider = windowText,
                FrozenEdge = windowText,
                HeaderBackground = window,
                HeaderHover = window,
                HeaderPressed = window,
                HeaderText = ThemeColors.System("SystemColorButtonTextColor", windowText),
                Selection = highlight,
                SelectedText = ThemeColors.System("SystemColorHighlightTextColor", SystemFallbacks.Black),
                Focus = windowText,
                DefaultValue = windowText,
                DeletedText = windowText,
                // Drawn as outlines, since a wash would hide the system's own colors.
                FindMatch = ThemeColors.System("SystemColorHotlightColor", windowText),
                FindCurrent = highlight,
            };
        }
        var dark = theme == ElementTheme.Dark;
        // Dark wears the DesignTokens palette, so the grid and the editor read as one surface; light keeps the system colors.
        Color Dark(Color token, string key, Color light) => dark ? token : ThemeColors.Theme(key, theme, light);
        var text = Dark(DesignTokens.TextPrimary, "TextFillColorPrimary", SystemFallbacks.TextLight);
        var accent = ThemeColors.Theme("SystemAccentColor", theme, SystemFallbacks.Accent);
        return new GridColors
        {
            // What a focused TextBox and the SQL editor sit on.
            Background = Dark(DesignTokens.Background, "SolidBackgroundFillColorQuarternary", SystemFallbacks.White),
            Text = text,
            Placeholder = Dark(DesignTokens.TextSecondary, "TextFillColorTertiary", SystemFallbacks.TextTertiaryLight),
            CutMark = Dark(DesignTokens.TextSecondary, "TextFillColorTertiary", SystemFallbacks.TextTertiaryLight),
            RowNumber = Dark(DesignTokens.TextSecondary, "TextFillColorSecondary", SystemFallbacks.TextSecondaryLight),
            Divider = Dark(DesignTokens.Border, "DividerStrokeColorDefault", SystemFallbacks.DividerLight),
            FrozenEdge = Dark(DesignTokens.Border, "ControlStrongStrokeColorDefault", SystemFallbacks.TextTertiaryLight),
            HeaderBackground = Dark(DesignTokens.Panel, "SolidBackgroundFillColorSecondary", SystemFallbacks.BackgroundSecondaryLight),
            HeaderHover = Dark(DesignTokens.Hover, "SolidBackgroundFillColorTertiary", SystemFallbacks.BackgroundTertiaryLight),
            HeaderPressed = Dark(DesignTokens.Pressed, "SolidBackgroundFillColorBase", SystemFallbacks.BackgroundSecondaryLight),
            HeaderText = Dark(DesignTokens.TextPrimary, "TextFillColorSecondary", SystemFallbacks.TextSecondaryLight),
            // At 80% over a pending tint, so the tint still shows through the selection.
            Selection = dark
                ? DesignTokens.WithAlpha(DesignTokens.Selection, 0xCC)
                : DesignTokens.WithAlpha(accent, 0x3A),
            SelectedText = dark ? DesignTokens.TextPrimary : text,
            Focus = Dark(DesignTokens.Focus, "AccentFillColorDefault", SystemFallbacks.FocusLight),
            // The accent shade AccentTextFillColorPrimary takes, should the key be missing.
            DefaultValue = ThemeColors.Theme("AccentTextFillColorPrimary", theme,
                ThemeColors.Theme(dark ? "SystemAccentColorLight3" : "SystemAccentColorDark2", theme,
                    dark ? SystemFallbacks.AccentTextDark : SystemFallbacks.AccentTextLight)),
            DeletedText = Dark(DesignTokens.Red, "SystemFillColorCritical", SystemFallbacks.CriticalLight),
            ModifiedFill = Dark(DesignTokens.PendingFill, "SystemFillColorCautionBackground", SystemFallbacks.CautionFillLight),
            InsertedFill = Dark(DesignTokens.InsertedFill, "SystemFillColorSuccessBackground", SystemFallbacks.SuccessFillLight),
            DeletedFill = Dark(DesignTokens.DeletedFill, "SystemFillColorCriticalBackground", SystemFallbacks.CriticalFillLight),
            Highlights = dark ? DesignTokens.HighlightWashesDark : DesignTokens.HighlightWashesLight,
            FindMatch = dark ? DesignTokens.FindMatchDark : DesignTokens.FindMatchLight,
            FindCurrent = dark ? DesignTokens.FindCurrentDark : DesignTokens.FindCurrentLight,
            // Dark stripes are the row-alternate token; light keeps the subtle fill a list item rests on.
            Stripe = Dark(DesignTokens.RowAlternate, "SubtleFillColorSecondary", SystemFallbacks.SubtleFillLight),
        };
    }

}
