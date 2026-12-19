namespace TablePro.Editor.Model;

// Keyword casing over the lexer's own spans, so only words the grammar calls keywords change and a
// string, a comment or a name the user typed keeps its case. Uppercase is one character for one,
// so offsets and the caret stand where the formatter left them.
public static class KeywordCasing
{
    public static string Uppercase(string text, ReadOnlySpan<SyntaxSpan> spans, byte keywordKind)
    {
        ArgumentNullException.ThrowIfNull(text);
        char[]? changed = null;
        foreach (var span in spans)
        {
            if (span.Kind != keywordKind || span.Start < 0 || span.Length <= 0 || span.Start + span.Length > text.Length)
            {
                continue;
            }

            for (var index = span.Start; index < span.Start + span.Length; index++)
            {
                var upper = char.ToUpperInvariant(text[index]);
                if (upper != text[index])
                {
                    changed ??= text.ToCharArray();
                    changed[index] = upper;
                }
            }
        }

        return changed is null ? text : new string(changed);
    }
}
