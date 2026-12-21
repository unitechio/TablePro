using System.Globalization;
using TablePro.Interop;

namespace TablePro.App.Model;

// The order the folders show in, as DataGrip lists a schema's objects.
public enum FolderKind
{
    Tables,
    Views,
    MaterializedViews,
    ForeignTables,
    DbLinks,
    Sequences,
    Functions,
    Procedures,
    Packages,
    Types,
    Synonyms,
    Triggers,
    Dictionaries,
    Keys,
    Other,
}

// Members: what a package or type row opens into, keyed by that row's
// entry: its body, then a package's routines and types. A folder with
// no such rows holds an empty map.
public sealed record ObjectFolder(
    FolderKind Kind,
    IReadOnlyList<ObjectEntry> Objects,
    IReadOnlyDictionary<ObjectEntry, IReadOnlyList<ObjectEntry>> Members);

// TreeView is not virtualized, so a folder shows its first PageSize objects and a filter uses a virtualized list.
public static class ObjectFolders
{
    public const int PageSize = 500;

    // The culture is passed in, since a schema's objects are sorted off the UI thread.
    public static IReadOnlyList<ObjectFolder> Group(IEnumerable<ObjectEntry> objects, CultureInfo culture)
    {
        ArgumentNullException.ThrowIfNull(objects);
        ArgumentNullException.ThrowIfNull(culture);
        var names = StringComparer.Create(culture, ignoreCase: true);
        var entries = objects.ToList();
        var owners = new HashSet<ObjectEntry>(
            entries.Where(entry => entry.Kind is ObjectKind.Package or ObjectKind.Type));
        var members = new Dictionary<ObjectEntry, List<ObjectEntry>>();
        var top = new List<ObjectEntry>();
        foreach (var entry in entries)
        {
            if (OwnerOf(entry) is { } owner && owners.Contains(owner))
            {
                if (!members.TryGetValue(owner, out var held))
                {
                    members[owner] = held = [];
                }

                held.Add(entry);
            }
            else
            {
                top.Add(entry);
            }
        }

        return
        [
            .. top
                .GroupBy(entry => Folder(entry.Kind))
                .OrderBy(group => group.Key)
                .Select(group => new ObjectFolder(
                    group.Key,
                    [.. group.OrderBy(entry => entry.Name, names)],
                    members
                        .Where(pair => Folder(pair.Key.Kind) == group.Key)
                        .ToDictionary(
                            pair => pair.Key,
                            pair => (IReadOnlyList<ObjectEntry>)
                                [.. pair.Value.OrderBy(MemberRank).ThenBy(entry => entry.Name, names)]))),
        ];
    }

    // The package or type a row belongs under, or null for a row of its
    // own: a body under its specification, a routine or type under the
    // package that declares it. A trigger's parent is its table, which
    // holds no members here.
    public static ObjectEntry? OwnerOf(ObjectEntry entry)
    {
        ArgumentNullException.ThrowIfNull(entry);
        return entry.Kind switch
        {
            ObjectKind.PackageBody => new ObjectEntry(entry.Schema, entry.Name, ObjectKind.Package, null),
            ObjectKind.TypeBody => new ObjectEntry(entry.Schema, entry.Name, ObjectKind.Type, null),
            ObjectKind.Function or ObjectKind.Procedure or ObjectKind.Type
                when entry.ParentTable is { Length: > 0 } package =>
                new ObjectEntry(entry.Schema, package, ObjectKind.Package, null),
            _ => null,
        };
    }

    // A routine or type a package declares: it opens as the package's
    // definition and no drop names it alone.
    public static bool IsPackageMember(ObjectEntry entry) =>
        entry.ParentTable is { Length: > 0 }
        && entry.Kind is ObjectKind.Function or ObjectKind.Procedure or ObjectKind.Type;

    private static int MemberRank(ObjectEntry entry) => entry.Kind switch
    {
        ObjectKind.PackageBody or ObjectKind.TypeBody => 0,
        ObjectKind.Function or ObjectKind.Procedure => 1,
        _ => 2,
    };

    public static FolderKind Folder(ObjectKind kind) => kind switch
    {
        ObjectKind.Table or ObjectKind.PartitionedTable => FolderKind.Tables,
        ObjectKind.View => FolderKind.Views,
        ObjectKind.MaterializedView => FolderKind.MaterializedViews,
        ObjectKind.ForeignTable => FolderKind.ForeignTables,
        ObjectKind.DbLink => FolderKind.DbLinks,
        ObjectKind.Sequence => FolderKind.Sequences,
        ObjectKind.Function => FolderKind.Functions,
        ObjectKind.Procedure => FolderKind.Procedures,
        ObjectKind.Package or ObjectKind.PackageBody => FolderKind.Packages,
        ObjectKind.Type or ObjectKind.TypeBody => FolderKind.Types,
        ObjectKind.Synonym => FolderKind.Synonyms,
        ObjectKind.Trigger => FolderKind.Triggers,
        ObjectKind.Dictionary => FolderKind.Dictionaries,
        ObjectKind.Key => FolderKind.Keys,
        _ => FolderKind.Other,
    };

    public static bool HasRows(ObjectKind kind) => kind is ObjectKind.Table or ObjectKind.PartitionedTable
        or ObjectKind.View or ObjectKind.MaterializedView or ObjectKind.ForeignTable;

    // As the core's ObjectKind::has_definition: it opens as SQL to read rather than rows to page.
    public static bool HasDefinition(ObjectKind kind) => kind is ObjectKind.Function or ObjectKind.Procedure
        or ObjectKind.Sequence or ObjectKind.Trigger or ObjectKind.Package or ObjectKind.PackageBody
        or ObjectKind.Type or ObjectKind.TypeBody or ObjectKind.Synonym or ObjectKind.DbLink;
}

// Every object of a connection in the filter's order, sorted once so that a keystroke only scans it.
public sealed class ObjectCatalog
{
    private const int CancelCheckInterval = 1024;

    private readonly ObjectEntry[] _sorted;
    private readonly CompareInfo _compare;

    public ObjectCatalog(IEnumerable<ObjectEntry> objects, CultureInfo culture)
    {
        ArgumentNullException.ThrowIfNull(objects);
        ArgumentNullException.ThrowIfNull(culture);
        var names = StringComparer.Create(culture, ignoreCase: true);
        _compare = culture.CompareInfo;
        _sorted = [.. objects.OrderBy(entry => entry.Name, names).ThenBy(entry => entry.Schema, names)];
    }

    public int Count => _sorted.Length;

    // Names that start with the text come first; both parts keep the catalog's order, so the list reads by name.
    public IReadOnlyList<ObjectEntry> Filter(string text, CancellationToken cancellationToken = default)
    {
        var needle = text?.Trim() ?? string.Empty;
        if (needle.Length == 0)
        {
            return [];
        }

        var starting = new List<ObjectEntry>();
        var containing = new List<ObjectEntry>();
        for (var index = 0; index < _sorted.Length; index++)
        {
            if (index % CancelCheckInterval == 0)
            {
                cancellationToken.ThrowIfCancellationRequested();
            }

            var entry = _sorted[index];
            if (_compare.IndexOf(entry.Name, needle, CompareOptions.IgnoreCase) < 0)
            {
                continue;
            }

            (_compare.IsPrefix(entry.Name, needle, CompareOptions.IgnoreCase) ? starting : containing).Add(entry);
        }

        starting.AddRange(containing);
        return starting;
    }
}
