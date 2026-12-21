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

    public static Color WithAlpha(Color color, byte alpha) => Color.FromArgb(alpha, color.R, color.G, color.B);
}
