using TablePro.Editor.Model;
using TablePro.Graphics;

namespace TablePro.Editor;

// The gutter's two host-fed marks, as DataGrip shows them: a check and the elapsed time beside a statement
// that ran, and a badge with a squiggle where a diagnostic sits. The editor only draws them; running the
// statement and finding the problem stay the host's, which hands both over through here.
public sealed partial class SqlEditor
{
    private readonly Dictionary<int, StatementExecutionMark> _executionMarks = [];
    private IReadOnlyList<EditorDiagnostic> _diagnostics = [];

    public IReadOnlyList<EditorDiagnostic> Diagnostics => _diagnostics;

    // The execution column exists only while a mark does, so an editor that never ran keeps its narrow gutter.
    private float ExecutionColumnWidth =>
        _executionMarks.Count == 0 ? 0 : (float)DesignTokens.EditorExecutionColumnWidth;

    public void MarkExecuted(int line, TimeSpan elapsed, bool succeeded = true)
    {
        var hadColumn = _executionMarks.Count > 0;
        _executionMarks[Math.Max(0, line)] = new StatementExecutionMark(Math.Max(0, line), elapsed, succeeded);
        MarksChanged(hadColumn);
    }

    public void SetExecutionMarks(IEnumerable<StatementExecutionMark> marks)
    {
        ArgumentNullException.ThrowIfNull(marks);
        var hadColumn = _executionMarks.Count > 0;
        _executionMarks.Clear();
        foreach (var mark in marks)
        {
            _executionMarks[Math.Max(0, mark.Line)] = mark;
        }
        MarksChanged(hadColumn);
    }

    public void ClearExecutionMarks()
    {
        var hadColumn = _executionMarks.Count > 0;
        _executionMarks.Clear();
        MarksChanged(hadColumn);
    }

    // Ranges are held inside the document as it stands; the host re-sends them after an edit it cares about.
    public void SetDiagnostics(IEnumerable<EditorDiagnostic> diagnostics)
    {
        ArgumentNullException.ThrowIfNull(diagnostics);
        _diagnostics = diagnostics.Select(diagnostic => diagnostic.ClampedTo(Document.Length)).ToArray();
        Invalidate();
    }

    public void ClearDiagnostics() => SetDiagnostics([]);

    private void MarksChanged(bool hadColumn)
    {
        if (hadColumn != _executionMarks.Count > 0)
        {
            // The gutter widened or narrowed, so wrapped rows break elsewhere.
            UpdateWrap();
            UpdateScrollBars();
        }
        Invalidate();
    }

    // The worst diagnostic starting on a line, for its gutter badge; null where the line is clean.
    private EditorDiagnosticSeverity? DiagnosticOnLine(int line)
    {
        EditorDiagnosticSeverity? worst = null;
        foreach (var diagnostic in _diagnostics)
        {
            if (Document.GetLineFromOffset(diagnostic.Start) != line)
            {
                continue;
            }
            if (diagnostic.Severity == EditorDiagnosticSeverity.Error)
            {
                return EditorDiagnosticSeverity.Error;
            }
            worst = diagnostic.Severity;
        }
        return worst;
    }
}
