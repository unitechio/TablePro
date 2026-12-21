namespace TablePro.App.Model;

// Which schemas the object tree shows, as DataGrip's schema picker decides: the default schema alone
// until the user ticks more, then exactly the ticked ones.
public static class SchemaVisibility
{
    public static IReadOnlyList<string> Shown(
        IReadOnlyList<string> all, string? defaultSchema, IReadOnlyList<string>? saved)
    {
        if (saved is null)
        {
            return defaultSchema is not null && all.Contains(defaultSchema, StringComparer.OrdinalIgnoreCase)
                ? [all.First(name => string.Equals(name, defaultSchema, StringComparison.OrdinalIgnoreCase))]
                : all.Take(1).ToList();
        }

        var picked = all
            .Where(name => saved.Contains(name, StringComparer.OrdinalIgnoreCase))
            .ToList();
        return picked.Count > 0 ? picked : Shown(all, defaultSchema, null);
    }

    public static ShownSchemaMap Normalize(ShownSchemaMap? saved)
    {
        var clean = new ShownSchemaMap();
        foreach (var (key, names) in saved ?? [])
        {
            if (string.IsNullOrWhiteSpace(key) || names is null)
            {
                continue;
            }

            var list = names
                .Where(name => !string.IsNullOrWhiteSpace(name))
                .Select(name => name.Trim())
                .Distinct(StringComparer.OrdinalIgnoreCase)
                .ToList();
            if (list.Count > 0)
            {
                clean[key.Trim()] = list;
            }
        }

        return clean;
    }

    // A pattern like DataGrip's "add pattern": * and ? wildcards, case-insensitive.
    public static bool MatchesPattern(string name, string pattern)
    {
        var text = pattern.Trim();
        if (text.Length == 0)
        {
            return false;
        }

        var regex = "^" + System.Text.RegularExpressions.Regex.Escape(text)
            .Replace("\\*", ".*").Replace("\\?", ".") + "$";
        return System.Text.RegularExpressions.Regex.IsMatch(
            name, regex, System.Text.RegularExpressions.RegexOptions.IgnoreCase);
    }
}

// Shown schemas per connection, with value equality so settings compare as saved.
public sealed class ShownSchemaMap : Dictionary<string, List<string>>, IEquatable<ShownSchemaMap>
{
    public ShownSchemaMap()
        : base(StringComparer.Ordinal)
    {
    }

    public ShownSchemaMap(IDictionary<string, List<string>> source)
        : base(source, StringComparer.Ordinal)
    {
    }

    public bool Equals(ShownSchemaMap? other) =>
        other is not null && Count == other.Count
        && this.All(pair => other.TryGetValue(pair.Key, out var value) && value.SequenceEqual(pair.Value));

    public override bool Equals(object? obj) => Equals(obj as ShownSchemaMap);

    public override int GetHashCode()
    {
        var hash = default(HashCode);
        foreach (var pair in this.OrderBy(pair => pair.Key, StringComparer.Ordinal))
        {
            hash.Add(pair.Key);
            foreach (var name in pair.Value)
            {
                hash.Add(name);
            }
        }

        return hash.ToHashCode();
    }
}
