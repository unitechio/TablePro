using System.Globalization;

namespace TablePro.Editor.Model;

public enum EditorDiagnosticSeverity
{
    Error,
    Warning,
}

// One problem the host found in the text, by character offset as the core reports a run's error position.
// The editor draws its badge in the gutter and a squiggle under the range; the host owns the wording.
public sealed record EditorDiagnostic(
    int Start,
    int Length,
    string Message,
    EditorDiagnosticSeverity Severity = EditorDiagnosticSeverity.Error)
{
    public int End => Start + Length;

    // The range held inside a document of this length, so a stale diagnostic draws at the end, not past it.
    public EditorDiagnostic ClampedTo(int documentLength)
    {
        var start = Math.Clamp(Start, 0, Math.Max(0, documentLength));
        var length = Math.Clamp(Length, 0, Math.Max(0, documentLength - start));
        return this with { Start = start, Length = length };
    }
}

// A statement that ran, marked on its first line as DataGrip marks it: a check and how long it took.
// A failed run keeps its mark too, so the gutter says where it stopped; Succeeded picks the colour.
public sealed record StatementExecutionMark(int Line, TimeSpan Elapsed, bool Succeeded = true)
{
    // Short enough for the gutter column: whole milliseconds under a second, then seconds, then minutes.
    public string ElapsedText
    {
        get
        {
            var elapsed = Elapsed < TimeSpan.Zero ? TimeSpan.Zero : Elapsed;
            if (elapsed.TotalMilliseconds < 1000)
            {
                return string.Create(CultureInfo.InvariantCulture, $"{elapsed.TotalMilliseconds:0} ms");
            }
            if (elapsed.TotalSeconds < 60)
            {
                return string.Create(CultureInfo.InvariantCulture, $"{elapsed.TotalSeconds:0.#} s");
            }
            return string.Create(
                CultureInfo.InvariantCulture, $"{(int)elapsed.TotalMinutes} m {elapsed.Seconds} s");
        }
    }
}
