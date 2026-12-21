using Microsoft.UI.Xaml;
using TerraFX.Interop.DirectX;
using Windows.UI;

namespace TablePro.Graphics;

// Colors a control draws itself, read from WinUI's theme resources so they match the controls XAML draws.
internal static class ThemeColors
{
    public static Color FromArgb(uint argb) =>
        Color.FromArgb((byte)(argb >> 24), (byte)(argb >> 16), (byte)(argb >> 8), (byte)argb);

    public static DXGI_RGBA ToD2D(Color color) => new()
    {
        r = color.R / 255f,
        g = color.G / 255f,
        b = color.B / 255f,
        a = color.A / 255f,
    };

    public static Color System(string key, Color fallback) =>
        Application.Current?.Resources.TryGetValue(key, out var value) == true && value is Color color ? color : fallback;

    // Theme resources live in the theme dictionaries of the app's merged dictionaries, keyed Light, Dark or Default.
    public static Color Theme(string key, ElementTheme theme, Color fallback)
    {
        var resources = Application.Current?.Resources;
        if (resources is null)
        {
            return fallback;
        }
        var themeKey = theme == ElementTheme.Dark ? "Dark" : "Light";
        return Find(resources, key, themeKey) ?? fallback;

        static Color? Find(ResourceDictionary dictionary, string key, string themeKey)
        {
            foreach (var name in new[] { themeKey, "Default" })
            {
                if (dictionary.ThemeDictionaries.TryGetValue(name, out var themed) && themed is ResourceDictionary inner
                    && inner.TryGetValue(key, out var value) && value is Color color)
                {
                    return color;
                }
            }
            foreach (var merged in dictionary.MergedDictionaries)
            {
                if (Find(merged, key, themeKey) is Color found)
                {
                    return found;
                }
            }
            return dictionary.TryGetValue(key, out var plain) && plain is Color direct ? direct : null;
        }
    }
}

// The one home for the DataGrip Dark tokens, so grid, editor and App.xaml's mirrored brushes cannot drift; light and high contrast keep system colors.
internal static class DesignTokens
{
    public static readonly Color Background = ThemeColors.FromArgb(0xFF1E1F22u);

    public static readonly Color Panel = ThemeColors.FromArgb(0xFF2B2D30u);

    public static readonly Color RowAlternate = ThemeColors.FromArgb(0xFF26282Bu);

    public static readonly Color Border = ThemeColors.FromArgb(0xFF393B40u);

    public static readonly Color TextPrimary = ThemeColors.FromArgb(0xFFDFE1E5u);

    public static readonly Color TextSecondary = ThemeColors.FromArgb(0xFF868A91u);

    public static readonly Color TextTertiary = ThemeColors.FromArgb(0xFF5A5D63u);

    public static readonly Color Selection = ThemeColors.FromArgb(0xFF2E436Eu);

    public static readonly Color Focus = ThemeColors.FromArgb(0xFF3574F0u);

    public static readonly Color Hover = ThemeColors.FromArgb(0xFF393B40u);

    public static readonly Color Pressed = ThemeColors.FromArgb(0xFF43454Au);

    public static readonly Color Green = ThemeColors.FromArgb(0xFF5FB865u);

    public static readonly Color Red = ThemeColors.FromArgb(0xFFF75464u);

    public static readonly Color Pending = ThemeColors.FromArgb(0xFFE0BB65u);

    // Pending, inserted and deleted rows wash at 15% so the cell text and the selection still read over them.
    public static readonly Color PendingFill = WithAlpha(Pending, 0x26);

    public static readonly Color InsertedFill = WithAlpha(Green, 0x26);

    public static readonly Color DeletedFill = WithAlpha(Red, 0x26);

    public static readonly Color SyntaxKeyword = ThemeColors.FromArgb(0xFFCF8E6Du);

    public static readonly Color SyntaxString = ThemeColors.FromArgb(0xFF6AAB73u);

    public static readonly Color SyntaxNumber = ThemeColors.FromArgb(0xFF2AACB8u);

    public static readonly Color SyntaxComment = ThemeColors.FromArgb(0xFF7A7E85u);

    public static readonly Color SyntaxIdentifier = ThemeColors.FromArgb(0xFFBCBEC4u);

    public static readonly Color Transparent = ThemeColors.FromArgb(0x00000000u);

    // The overlay scrollbar's thumb, resting and under the pointer; the track stays transparent.
    public static readonly Color ScrollThumb = ThemeColors.FromArgb(0xFF4E5157u);

    public static readonly Color ScrollThumbHover = ThemeColors.FromArgb(0xFF5F6268u);

    public static readonly Color ScrollThumbLight = ThemeColors.FromArgb(0xFFB8BABEu);

    public static readonly Color ScrollThumbHoverLight = ThemeColors.FromArgb(0xFF9A9DA3u);

    // Find washes: every match in yellow, the current one in orange, as a browser marks them.
    public static readonly Color FindMatchDark = ThemeColors.FromArgb(0x66C8A800u);

    public static readonly Color FindMatchLight = ThemeColors.FromArgb(0x99FFEB3Bu);

    public static readonly Color FindCurrentDark = ThemeColors.FromArgb(0xB3D86A00u);

    public static readonly Color FindCurrentLight = ThemeColors.FromArgb(0xCCFF9632u);

    public static readonly Color EditorFindMatchDark = ThemeColors.FromArgb(0x80A27A00u);

    public static readonly Color EditorFindMatchLight = ThemeColors.FromArgb(0x80FFD54Fu);

    // One wash per highlight colour, in HighlightColor's order: red, orange, yellow, green, blue, purple, gray.
    public static readonly Color[] HighlightWashesDark =
    [
        ThemeColors.FromArgb(0x4DE74856u), ThemeColors.FromArgb(0x4DF7630Cu), ThemeColors.FromArgb(0x40FCE100u),
        ThemeColors.FromArgb(0x4016C60Cu), ThemeColors.FromArgb(0x4D3A96DDu), ThemeColors.FromArgb(0x4DB4A0FFu),
        ThemeColors.FromArgb(0x40A0A0A0u),
    ];

    public static readonly Color[] HighlightWashesLight =
    [
        ThemeColors.FromArgb(0x38D13438u), ThemeColors.FromArgb(0x38F7630Cu), ThemeColors.FromArgb(0x59FFB900u),
        ThemeColors.FromArgb(0x33107C10u), ThemeColors.FromArgb(0x330078D4u), ThemeColors.FromArgb(0x388764B8u),
        ThemeColors.FromArgb(0x387A7574u),
    ];

    // Syntax colours when no scheme is picked, indexed by SyntaxKind; a scheme's own table wins over these.
    public static readonly Color?[] SyntaxFallbackDark =
    [
        null, ThemeColors.FromArgb(0xFF569CD6u), ThemeColors.FromArgb(0xFFCE9178u), ThemeColors.FromArgb(0xFF9CDCFEu),
        ThemeColors.FromArgb(0xFFB5CEA8u), ThemeColors.FromArgb(0xFF6A9955u), null, null,
    ];

    public static readonly Color?[] SyntaxFallbackLight =
    [
        null, ThemeColors.FromArgb(0xFF0000FFu), ThemeColors.FromArgb(0xFFA31515u), ThemeColors.FromArgb(0xFF001080u),
        ThemeColors.FromArgb(0xFF098658u), ThemeColors.FromArgb(0xFF008000u), null, null,
    ];

    public const double SpacingSmall = 4;

    public const double SpacingMedium = 8;

    public const double SpacingLarge = 12;

    // Controls round at 4; panels and rows stay square, as DataGrip's tool windows do.
    public const double RadiusControl = 4;

    public const double RadiusPanel = 0;

    public static CornerRadius ControlCornerRadius => new(RadiusControl);

    public static CornerRadius PanelCornerRadius => new(RadiusPanel);

    public const double FontSizeCaption = 11;

    public const double FontSizeSmall = 12;

    public const double FontSizeBody = 13;

    public const double FontSizeEditor = 13;

    // Tree rows sit at DataGrip's density; menu and dropdown rows keep a taller click target.
    public const double TreeItemMinHeight = 22;

    public const double MenuItemMinHeight = 28;

    // The grid's density at the base font size: rows, the frozen header and the row-number gutter.
    public const double GridRowHeight = 24;

    public const double GridHeaderHeight = 28;

    public const double GridGutterWidth = 40;

    // DataGrip's overlay scrollbar: thin at rest, wider under the pointer, gone a second after use.
    public const double ScrollBarWidth = 8;

    public const double ScrollBarHoverWidth = 12;

    public const double ScrollBarAutoHideSeconds = 1;

    // The editor gutter's execution column, wide enough for a check and a short elapsed time.
    public const double EditorExecutionColumnWidth = 72;

    public static Color WithAlpha(Color color, byte alpha) => Color.FromArgb(alpha, color.R, color.G, color.B);
}

// The values WinUI's own theme resources hold, for when a key is missing; light and high contrast read the
// resources first, so these only keep a control readable in a host without them. One home, beside the tokens.
internal static class SystemFallbacks
{
    public static readonly Color Black = ThemeColors.FromArgb(0xFF000000u);

    public static readonly Color White = ThemeColors.FromArgb(0xFFFFFFFFu);

    public static readonly Color Highlight = ThemeColors.FromArgb(0xFF1AEBFFu);

    public static readonly Color Hotlight = ThemeColors.FromArgb(0xFFFFFF00u);

    public static readonly Color Accent = ThemeColors.FromArgb(0xFF0078D4u);

    public static readonly Color AccentTextDark = ThemeColors.FromArgb(0xFF99EBFFu);

    public static readonly Color AccentTextLight = ThemeColors.FromArgb(0xFF003E92u);

    public static readonly Color TextLight = ThemeColors.FromArgb(0xE4000000u);

    public static readonly Color TextSecondaryLight = ThemeColors.FromArgb(0x9E000000u);

    public static readonly Color TextTertiaryLight = ThemeColors.FromArgb(0x72000000u);

    public static readonly Color TextTertiaryDark = ThemeColors.FromArgb(0x8BFFFFFFu);

    public static readonly Color DividerLight = ThemeColors.FromArgb(0x0F000000u);

    public static readonly Color SubtleFillLight = ThemeColors.FromArgb(0x09000000u);

    public static readonly Color SubtleFillDark = ThemeColors.FromArgb(0x0FFFFFFFu);

    public static readonly Color StatementBandLight = ThemeColors.FromArgb(0x0D000000u);

    public static readonly Color StatementBandDark = ThemeColors.FromArgb(0x0DFFFFFFu);

    public static readonly Color FoldChipLight = ThemeColors.FromArgb(0x06000000u);

    public static readonly Color FoldChipDark = ThemeColors.FromArgb(0x0AFFFFFFu);

    public static readonly Color BackgroundSecondaryDark = ThemeColors.FromArgb(0xFF1C1C1Cu);

    public static readonly Color BackgroundSecondaryLight = ThemeColors.FromArgb(0xFFF3F3F3u);

    public static readonly Color BackgroundTertiaryLight = ThemeColors.FromArgb(0xFFF9F9F9u);

    public static readonly Color FocusLight = ThemeColors.FromArgb(0xFF005FB8u);

    public static readonly Color CriticalLight = ThemeColors.FromArgb(0xFFC42B1Cu);

    public static readonly Color SuccessLight = ThemeColors.FromArgb(0xFF107C10u);

    public static readonly Color CautionLight = ThemeColors.FromArgb(0xFF9D5D00u);

    public static readonly Color CautionFillLight = ThemeColors.FromArgb(0xFFFFF4CEu);

    public static readonly Color SuccessFillLight = ThemeColors.FromArgb(0xFFDFF6DDu);

    public static readonly Color CriticalFillLight = ThemeColors.FromArgb(0xFFFDE7E9u);
}
