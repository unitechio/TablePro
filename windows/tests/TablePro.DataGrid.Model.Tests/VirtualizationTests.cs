using System.Diagnostics;

namespace TablePro.DataGrid.Model.Tests;

// The acceptance shape: 100,000 rows by 200 columns, read a viewport at a time. Only the tiles a
// viewport touches may be fetched, however far into the result it sits.
public sealed class VirtualizationTests
{
    [Fact]
    public void AViewportOverAHundredThousandRowsByTwoHundredColumnsFetchesOnlyItsTiles()
    {
        var data = new FakeGridData(100_000, 200);
        using var cache = new CellCache(data.OpenReader());
        var started = Stopwatch.GetTimestamp();
        foreach (var top in new[] { 0, 50_000, 99_960 })
        {
            var reads = data.Reads;
            for (var row = top; row < top + 40; row++)
            {
                for (var column = 188; column < 200; column++)
                {
                    _ = cache.Get(row, column, 64);
                }
            }
            // 40 rows span at most 2 row tiles and 12 columns at most 2 column tiles.
            Assert.True(data.Reads - reads <= 4, $"viewport at {top} fetched {data.Reads - reads} tiles");
        }
        Assert.Equal("r99999c199", cache.Get(99_999, 199, 64).Text.ToString());
        Assert.True(cache.BlockCount <= 256);
        Assert.True(Stopwatch.GetElapsedTime(started).TotalSeconds < 5);
    }

    [Fact]
    public void SelectionSpansTheWholeResultWithoutPerCellState()
    {
        var selection = new GridSelection();
        selection.Select(0, 0, extend: false);
        selection.Select(99_999, 199, extend: true);
        var range = selection.Range(100_000, 200);
        Assert.Equal(100_000, range.RowCount);
        Assert.Equal(200, range.ColumnCount);
        Assert.Equal(20_000_000L, range.CellCount);
        Assert.True(range.Contains(99_999, 199));

        selection.SelectRows(10, extend: false, focusColumn: 3);
        selection.SelectRows(99_999, extend: true, focusColumn: 3);
        range = selection.Range(100_000, 200);
        Assert.Equal(new CellRange(10, 0, 99_999, 199), range);

        selection.SelectAll();
        Assert.Equal(new CellRange(0, 0, 99_999, 199), selection.Range(100_000, 200));
    }

    [Fact]
    public void FrozenColumnsAndTheGutterStayPutAtTwoHundredColumns()
    {
        var columns = new GridColumns(200, 140) { RowHeaderWidth = 40, FrozenCount = 2 };
        Assert.Equal(40, columns.PaneX(0));
        Assert.Equal(180, columns.PaneX(1));
        Assert.Equal(320, columns.FrozenWidth);
        Assert.Equal(0, columns.PaneX(2));
        Assert.Equal((198, 199), columns.ScrollRange(27_440, 280));
        Assert.Equal(-1, columns.FrozenColumnAt(39));
        Assert.Equal(1, columns.FrozenColumnAt(319));
    }
}
