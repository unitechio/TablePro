using System.Text.RegularExpressions;

namespace TablePro.App.Model;

// Where an error's own help lives: a web search for its code or its
// words, and for an Oracle code the vendor's error-help page, which
// carries the cause and the action for that code.
public static partial class ErrorHelp
{
    // ORA-12541, TNS-12541, PLS-00201 and the like, as the server
    // writes them at the head of its message.
    [GeneratedRegex(@"\b(ORA|TNS|PLS|SP2)-(\d{4,5})\b", RegexOptions.IgnoreCase)]
    private static partial Regex OracleCode();

    // The Oracle code in the message, upper-case as Oracle writes it,
    // or null where the message carries none.
    public static string? CodeOf(string? message)
    {
        if (string.IsNullOrWhiteSpace(message))
        {
            return null;
        }

        var match = OracleCode().Match(message);
        return match.Success
            ? match.Groups[1].Value.ToUpperInvariant() + "-" + match.Groups[2].Value
            : null;
    }

    // A search for the code where there is one, else for the message's
    // first line, since the rest is often this machine's own detail.
    public static Uri SearchUri(string message)
    {
        ArgumentNullException.ThrowIfNull(message);
        var query = CodeOf(message) is { } code
            ? "Oracle " + code
            : message.Split('\n')[0].Trim();
        return new Uri("https://www.google.com/search?q=" + Uri.EscapeDataString(query));
    }

    // Oracle's error-help page for the code in the message, or null
    // where there is no code to look up.
    public static Uri? TroubleshootingUri(string? message) =>
        CodeOf(message) is { } code
            ? new Uri("https://docs.oracle.com/error-help/db/" + code.ToLowerInvariant() + "/")
            : null;
}
