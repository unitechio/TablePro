using System.Globalization;
using TablePro.Interop;

namespace TablePro.DataGrid.Model;

// A view over another grid's rows, as a local filter or a transpose shows them: the cells are the
// data's own, read through its reader, so a pending edit shows where its row shows. The view is
// read only in the host, since its rows and columns are not the data's own places.
public sealed class RowFilteredGridData : IGridData
{
    private readonly IGridData _data;
    private readonly int[] _rows;

    public RowFilteredGridData(IGridData data, IReadOnlyList<int> rows)
    {
        ArgumentNullException.ThrowIfNull(data);
        ArgumentNullException.ThrowIfNull(rows);
        _data = data;
        _rows = [.. rows];
    }

    public int RowCount => _rows.Length;

    public int ColumnCount => _data.ColumnCount;

    // The data row a shown row reads, for a host that names the row it shows.
    public int DataRow(int row) => _rows[row];

    public string GetColumnName(int column) => _data.GetColumnName(column);

    public IGridReader OpenReader() => new Reader(_data, _data.OpenReader(), _rows);

    private sealed class Reader(IGridData data, IGridReader inner, int[] rows) : IGridReader
    {
        private readonly CellBlock _scratch = new();

        public bool KeepsLineBreaks
        {
            get => inner.KeepsLineBreaks;
            set => inner.KeepsLineBreaks = value;
        }

        public GridDateFormat DateFormat
        {
            get => inner.DateFormat;
            set => inner.DateFormat = value;
        }

        public void Read(int firstRow, int rowCount, int firstColumn, int columnCount, int maxCharacters,
            CellBlock block)
        {
            ArgumentNullException.ThrowIfNull(block);
            var shown = Math.Clamp(rows.Length - firstRow, 0, Math.Max(0, rowCount));
            var columns = Math.Clamp(data.ColumnCount - firstColumn, 0, Math.Max(0, columnCount));
            if (shown == 0 || columns == 0)
            {
                block.Reset(firstRow, shown, firstColumn, columns, maxCharacters, KeepsLineBreaks);
                return;
            }

            // One read over the span the shown rows cover, so a window costs what the data's own does.
            var first = int.MaxValue;
            var last = int.MinValue;
            for (var row = firstRow; row < firstRow + shown; row++)
            {
                first = Math.Min(first, rows[row]);
                last = Math.Max(last, rows[row]);
            }

            inner.Read(first, last - first + 1, firstColumn, columns, maxCharacters, _scratch);
            block.Reset(firstRow, shown, firstColumn, columns, maxCharacters, KeepsLineBreaks);
            for (var column = firstColumn; column < firstColumn + columns; column++)
            {
                for (var row = firstRow; row < firstRow + shown; row++)
                {
                    block.Add(_scratch.Get(rows[row], column));
                }
            }
        }

        public string? ReadWhole(int row, int column) =>
            row >= 0 && row < rows.Length ? inner.ReadWhole(rows[row], column) : null;

        public void Dispose() => inner.Dispose();
    }
}

// The data turned on its side: a shown row is one of the data's columns and a shown column one of
// its rows, headed by the row's number. The first shown column names each field, as a record does.
public sealed class TransposedGridData : IGridData
{
    private readonly IGridData _data;
    private readonly string _fieldHeader;

    public TransposedGridData(IGridData data, string fieldHeader)
    {
        ArgumentNullException.ThrowIfNull(data);
        ArgumentNullException.ThrowIfNull(fieldHeader);
        _data = data;
        _fieldHeader = fieldHeader;
    }

    public int RowCount => _data.ColumnCount;

    public int ColumnCount => _data.RowCount + 1;

    public string GetColumnName(int column) =>
        column == 0 ? _fieldHeader : column.ToString(CultureInfo.InvariantCulture);

    public IGridReader OpenReader() => new Reader(_data, _data.OpenReader());

    private sealed class Reader(IGridData data, IGridReader inner) : IGridReader
    {
        private readonly CellBlock _scratch = new();

        public bool KeepsLineBreaks
        {
            get => inner.KeepsLineBreaks;
            set => inner.KeepsLineBreaks = value;
        }

        public GridDateFormat DateFormat
        {
            get => inner.DateFormat;
            set => inner.DateFormat = value;
        }

        public void Read(int firstRow, int rowCount, int firstColumn, int columnCount, int maxCharacters,
            CellBlock block)
        {
            ArgumentNullException.ThrowIfNull(block);
            var shownRows = Math.Clamp(data.ColumnCount - firstRow, 0, Math.Max(0, rowCount));
            var shownColumns = Math.Clamp(data.RowCount + 1 - firstColumn, 0, Math.Max(0, columnCount));
            // The data rows the window shows, past the field column.
            var firstDataRow = Math.Max(0, firstColumn - 1);
            var dataRows = Math.Clamp(data.RowCount - firstDataRow, 0,
                Math.Max(0, firstColumn + shownColumns - 1 - firstDataRow));
            if (shownRows > 0 && dataRows > 0)
            {
                inner.Read(firstDataRow, dataRows, firstRow, shownRows, maxCharacters, _scratch);
            }

            block.Reset(firstRow, shownRows, firstColumn, shownColumns, maxCharacters, KeepsLineBreaks);
            for (var column = firstColumn; column < firstColumn + shownColumns; column++)
            {
                for (var row = firstRow; row < firstRow + shownRows; row++)
                {
                    if (column == 0)
                    {
                        block.Add(data.GetColumnName(row), truncated: false);
                    }
                    else
                    {
                        block.Add(_scratch.Get(column - 1, row));
                    }
                }
            }
        }

        public string? ReadWhole(int row, int column) =>
            column == 0 ? data.GetColumnName(row) : inner.ReadWhole(column - 1, row);

        public void Dispose() => inner.Dispose();
    }
}
