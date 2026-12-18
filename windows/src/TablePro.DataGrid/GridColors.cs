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

    // Every other row's wash when Settings shows alternate rows; translucent, so the selection box shows through.
    public Color Stripe { get; init; }

    public bool HighContrast { get; init; }

    public static GridColors Resolve(ElementTheme theme)
    {
        if (new AccessibilitySettings().HighContrast)
        {
            var window = ThemeColors.System("SystemColorWindowColor", ThemeColors.FromArgb(0xFF000000u));
            var windowText = ThemeColors.System("SystemColorWindowTextColor", ThemeColors.FromArgb(0xFFFFFFFFu));
            var gray = ThemeColors.System("SystemColorGrayTextColor", windowText);
            var highlight = ThemeColors.System("SystemColorHighlightColor", ThemeColors.FromArgb(0xFF1AEBFFu));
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
                SelectedText = ThemeColors.System("SystemColorHighlightTextColor", ThemeColors.FromArgb(0xFF000000u)),
                Focus = windowText,
                DefaultValue = windowText,
                DeletedText = windowText,
                // Drawn as outlines, since a wash would hide the system's own colors.
                FindMatch = ThemeColors.System("SystemColorHotlightColor", windowText),
                FindCurrent = highlight,
            };
        }
        var dark = theme == ElementTheme.Dark;
        Color Themed(string key, uint light, uint darkValue) => ThemeColors.Theme(key, theme, ThemeColors.FromArgb(dark ? darkValue : light));
        // Dark wears the DataGrip Dark palette the editor scheme names, so the grid and the editor read as one surface.
        Color Dark(uint value, string key, uint light) => dark ? ThemeColors.FromArgb(value) : Themed(key, light, value);
        var text = Dark(0xFFBCBEC4u, "TextFillColorPrimary", 0xE4000000u);
        var accent = ThemeColors.Theme("SystemAccentColor", theme, ThemeColors.FromArgb(0xFF0078D4u));
        return new GridColors
        {
            // What a focused TextBox and the SQL editor sit on.
            Background = dark
                ? ThemeColors.FromArgb(0xFF1E1F22u)
                : Themed("SolidBackgroundFillColorQuarternary", 0xFFFFFFFFu, 0xFF2C2C2Cu),
            Text = text,
            Placeholder = Dark(0xFF7A7E85u, "TextFillColorTertiary", 0x72000000u),
            CutMark = Dark(0xFF7A7E85u, "TextFillColorTertiary", 0x72000000u),
            RowNumber = Dark(0xFF6F737Au, "TextFillColorSecondary", 0x9E000000u),
            Divider = Dark(0xFF393B40u, "DividerStrokeColorDefault", 0x0F000000u),
            FrozenEdge = Dark(0xFF393B40u, "ControlStrongStrokeColorDefault", 0x72000000u),
            HeaderBackground = Dark(0xFF2B2D30u, "SolidBackgroundFillColorSecondary", 0xFFF3F3F3u),
            HeaderHover = Dark(0xFF34373Bu, "SolidBackgroundFillColorTertiary", 0xFFF9F9F9u),
            HeaderPressed = Dark(0xFF2B2D30u, "SolidBackgroundFillColorBase", 0xFFF3F3F3u),
            HeaderText = Dark(0xFFBCBEC4u, "TextFillColorSecondary", 0x9E000000u),
            Selection = dark
                ? ThemeColors.FromArgb(0xCC214283u)
                : Color.FromArgb((byte)0x3A, accent.R, accent.G, accent.B),
            SelectedText = dark ? ThemeColors.FromArgb(0xFFDFE1E5u) : text,
            Focus = Dark(0xFF3574F0u, "AccentFillColorDefault", 0xFF005FB8u),
            // The accent shade AccentTextFillColorPrimary takes, should the key be missing.
            DefaultValue = ThemeColors.Theme("AccentTextFillColorPrimary", theme,
                ThemeColors.Theme(dark ? "SystemAccentColorLight3" : "SystemAccentColorDark2", theme,
                    ThemeColors.FromArgb(dark ? 0xFF99EBFFu : 0xFF003E92u))),
            DeletedText = Themed("SystemFillColorCritical", 0xFFC42B1Cu, 0xFFFF99A4u),
            ModifiedFill = Themed("SystemFillColorCautionBackground", 0xFFFFF4CEu, 0xFF433519u),
            InsertedFill = Themed("SystemFillColorSuccessBackground", 0xFFDFF6DDu, 0xFF393D1Bu),
            DeletedFill = Themed("SystemFillColorCriticalBackground", 0xFFFDE7E9u, 0xFF442726u),
            // The Windows palette's red, orange, yellow, green, blue, purple and gray as a light wash, as macOS washes
            // its system colors; dark rows take the lighter shades at a little more strength.
            Highlights = dark
                ? [Wash(0x4D, 0xE74856u), Wash(0x4D, 0xF7630Cu), Wash(0x40, 0xFCE100u), Wash(0x40, 0x16C60Cu),
                    Wash(0x4D, 0x3A96DDu), Wash(0x4D, 0xB4A0FFu), Wash(0x40, 0xA0A0A0u)]
                : [Wash(0x38, 0xD13438u), Wash(0x38, 0xF7630Cu), Wash(0x59, 0xFFB900u), Wash(0x33, 0x107C10u),
                    Wash(0x33, 0x0078D4u), Wash(0x38, 0x8764B8u), Wash(0x38, 0x7A7574u)],
            // As a browser's find: every match in yellow, the one it is on in orange.
            FindMatch = dark ? Wash(0x66, 0xC8A800u) : Wash(0x99, 0xFFEB3Bu),
            FindCurrent = dark ? Wash(0xB3, 0xD86A00u) : Wash(0xCC, 0xFF9632u),
            // The fill a list item rests on under the pointer, near macOS's alternate row color in both themes.
            Stripe = Dark(0x08FFFFFFu, "SubtleFillColorSecondary", 0x09000000u),
        };
    }

    private static Color Wash(byte alpha, uint rgb) =>
        Color.FromArgb(alpha, (byte)(rgb >> 16), (byte)(rgb >> 8), (byte)rgb);
}
