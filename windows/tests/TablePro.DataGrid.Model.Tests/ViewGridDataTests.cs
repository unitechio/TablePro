namespace TablePro.DataGrid.Model.Tests;

public sealed class ViewGridDataTests
{
    private static readonly TextGridData Rows = new(
        ["Id", "Name"],
        [
            ["1", "Ada"],
            ["2", null],
            ["3", "Grace"],
            ["4", "Edsger"],
        ]);

    [Fact]
    public void ALocalFilterShowsOnlyItsRowsInTheirOrder()
    {
        var filtered = new RowFilteredGridData(Rows, [3, 0]);
        using var reader = filtered.OpenReader();
        var block = new CellBlock();
        reader.Read(0, 10, 0, 2, 256, block);

        Assert.Equal(2, filtered.RowCount);
        Assert.Equal(2, filtered.ColumnCount);
        Assert.Equal("Name", filtered.GetColumnName(1));
        Assert.Equal(3, filtered.DataRow(0));
        Assert.Equal("4", block.Get(0, 0).Text.ToString());
        Assert.Equal("Edsger", block.Get(0, 1).Text.ToString());
        Assert.Equal("Ada", block.Get(1, 1).Text.ToString());
        Assert.Equal("Grace", new RowFilteredGridData(Rows, [2]).OpenReader().ReadWhole(0, 1));
        Assert.Null(reader.ReadWhole(5, 0));
    }

    [Fact]
    public void ALocalFilterKeepsNullAndReadsAWindowPartWayIn()
    {
        var filtered = new RowFilteredGridData(Rows, [0, 1, 2, 3]);
        using var reader = filtered.OpenReader();
        var block = new CellBlock();
        reader.Read(1, 2, 1, 1, 256, block);

        Assert.Equal(2, block.RowCount);
        Assert.True(block.Get(1, 1).IsNull);
        Assert.Equal("Grace", block.Get(2, 1).Text.ToString());
    }

    [Fact]
    public void ATransposePutsFieldsFirstAndOneColumnPerRow()
    {
        var transposed = new TransposedGridData(Rows, "Field");
        using var reader = transposed.OpenReader();
        var block = new CellBlock();
        reader.Read(0, 10, 0, 10, 256, block);

        Assert.Equal(2, transposed.RowCount);
        Assert.Equal(5, transposed.ColumnCount);
        Assert.Equal("Field", transposed.GetColumnName(0));
        Assert.Equal("1", transposed.GetColumnName(1));
        Assert.Equal("4", transposed.GetColumnName(4));
        Assert.Equal("Id", block.Get(0, 0).Text.ToString());
        Assert.Equal("Name", block.Get(1, 0).Text.ToString());
        Assert.Equal("1", block.Get(0, 1).Text.ToString());
        Assert.True(block.Get(1, 2).IsNull);
        Assert.Equal("Edsger", block.Get(1, 4).Text.ToString());
        Assert.Equal("Grace", reader.ReadWhole(1, 3));
        Assert.Equal("Name", reader.ReadWhole(1, 0));
    }

    [Fact]
    public void ATransposeWindowPastTheFieldColumnReadsItsRows()
    {
        var transposed = new TransposedGridData(Rows, "Field");
        using var reader = transposed.OpenReader();
        var block = new CellBlock();
        reader.Read(1, 1, 2, 2, 256, block);

        Assert.Equal(1, block.RowCount);
        Assert.Equal(2, block.ColumnCount);
        Assert.True(block.Get(1, 2).IsNull);
        Assert.Equal("Grace", block.Get(1, 3).Text.ToString());
    }
}
