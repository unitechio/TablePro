namespace TablePro.DataGrid.Model;

// The row heights Settings offers, as macOS offers them (windows/docs/decisions/0047-grid-display-settings.md).
public enum GridRowHeight
{
    Compact,
    Normal,
    Comfortable,
    Spacious,
}

public static class GridRowHeights
{
    // Normal is DataGrip's 24 px row at the 14 px base font; each step is 4 px.
    public static double AtBaseFont(GridRowHeight height) => height switch
    {
        GridRowHeight.Compact => 20,
        GridRowHeight.Comfortable => 28,
        GridRowHeight.Spacious => 32,
        _ => 24,
    };
}
