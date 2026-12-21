using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.Windows.Storage.Pickers;
using TablePro.App.Model;
using TablePro.App.Services;
using TablePro.DataGrid;
using TablePro.DataGrid.Model;
using TablePro.Editor;
using TablePro.Editor.Model;
using TablePro.Editor.Model.Vim;
using TablePro.Interop;
using Windows.System;

namespace TablePro.App.Views;

// What a query tab asks its workspace's assistant; Error is the server's, for Fix.
internal sealed record AssistantRequest(AiAction Action, string Statement, string? Error = null);

// The editor over the run's results; the run, the close, the transaction and the result's edits are QueryTab's.
public sealed partial class QueryTabView
    : UserControl, ITabContent, IQueryTabView, IQueryFileView, IResultEditView, IShareSource, IExportSource
{
    // In the order macOS lists them, after the editor's own commands.
    private static readonly AiAction[] EditorActions = [AiAction.Review, AiAction.Explain, AiAction.Optimize];

    private readonly QueryTab _model;
    private readonly GridRowsClipboard _rows;
    private readonly SessionShare<DatabaseSession> _share;
    private readonly IReadOnlyList<ExplainVariant> _explainVariants;
    private CancellationTokenSource? _explainCancel;
    private EditTarget _target;

    // What the results pane last said, which the status shows again once a save of the rows ends.
    private string _resultsStatus = string.Empty;
    private bool _listingDatabases;
    private bool _editQueued;
    private bool _closed;
    private DiskChange _diskChange;

    // The encoding the status bar names. The model keeps its own copy and does not report it back,
    // so the view follows the writes it can see: Save As always writes UTF-8 (QueryTab.SaveAsNewAsync),
    // a plain save keeps the file's encoding, and a reload adopts the file's encoding again.
    private SqlFileEncoding _encoding;

    // A file is read by the workspace off the UI thread and handed in as onDisk; a restored file tab shows its session
    // text and reads its file once it is in the strip (QueryTab.LoadRestoredFileAsync).
    internal QueryTabView(
        Workbench workbench,
        SessionShare<DatabaseSession> share,
        string title,
        string? sql,
        string? database = null,
        string? filePath = null,
        bool rolledBack = false,
        SqlFileStamp? fileStamp = null,
        bool fileUnsaved = false,
        SqlFileRead? onDisk = null,
        IReadOnlyList<int>? foldedLines = null,
        string? customTitle = null,
        bool? wrapText = null)
    {
        _share = share;
        _encoding = onDisk?.Format.Encoding ?? SqlFileEncoding.Utf8;
        var engineId = share.Session.EngineId;
        _explainVariants = QueryPlans.VariantsFor(engineId);
        var restoring = filePath is not null && onDisk is null;
        InitializeComponent();
        DisplaySettings.FollowKeys(this, ShowKeys);
        Results.ShowsEdits = true;
        Results.ShowsScriptList = workbench.Settings.ShowScriptResultsList;
        Results.ScriptListVisibilityChanged += (_, shown) =>
            workbench.UpdateSettings(settings => settings with { ShowScriptResultsList = shown });
        var grid = Results.GridView;
        SqlText.Text = onDisk?.Text ?? sql ?? string.Empty;
        SqlText.Lexer = new CoreSqlLexer(Grammars.For(engineId));
        DisplaySettings.Follow(SqlText);
        if (foldedLines is not null)
        {
            SqlText.RestoreFolds(foldedLines);
        }
        _model = new QueryTab(
            title,
            new CoreTabSession(share),
            this,
            Results,
            workbench.Engine(engineId)?.DataModel ?? DataModel.Relational,
            () => workbench.Settings,
            new SharedHistoryRecorder(workbench, share.Session, () => HistoryRecorded?.Invoke(this, EventArgs.Empty)),
            database,
            this,
            filePath,
            onDisk,
            restoring: restoring,
            resultEdits: this,
            customTitle: customTitle,
            wrapText: wrapText);
        Results.WrapsText = _model.WrapsText;
        SqlText.CompletionSource = new SessionCompletion(share.Session, () => _model.Database, workbench.GetSavedQueriesAsync);
        AutomationProperties.SetName(SqlText, Strings.Format("EditorName", _model.Title));
        ShowDatabase();
        ExplainButton.Visibility = _explainVariants.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        ShowTx(TransactionState.Idle, canCommit: false);
        _model.StateChanged += (_, _) => OnModelStateChanged();
        _model.FileSaved += (_, path) => FileSaved?.Invoke(this, path);
        _model.RunEnded += (_, end) => RunEnded?.Invoke(this, end);
        Results.StatusChanged += (_, status) =>
        {
            _resultsStatus = status;
            StatusText.Text = status;
        };
        Results.SortRequested += async (_, sort) => await _model.SortAsync(sort).ConfigureAwait(true);
        Results.ResultPicked += (_, _) => _model.ResultPicked();
        SqlText.GotFocus += (_, _) => _target = EditTarget.Editor;
        grid.GotFocus += (_, _) =>
        {
            _target = EditTarget.Grid;
            EditStateMayHaveChanged();
        };
        // The cell editor takes focus as it opens and gives it back as it closes, so Save and the closes follow it.
        grid.LostFocus += (_, _) => EditStateMayHaveChanged();
        Results.MessagesBox.GotFocus += (_, _) => _target = EditTarget.Messages;
        Results.JsonTextBox.GotFocus += (_, _) => _target = EditTarget.Messages;
        grid.ContextRequested += OnGridContextRequested;
        Results.ViewTransformChanged += (_, _) => UpdateEditing();
        grid.CellEditStarting += OnCellEditStarting;
        grid.CellEditCommitting += OnCellEditCommitting;
        grid.DeleteRequested += (_, _) => DeleteRows();
        grid.UndoRequested += (_, _) => _model.UndoRows();
        grid.RedoRequested += (_, _) => _model.RedoRows();
        _rows = new GridRowsClipboard(Results, _model, text => StatusText.Text = text, grid.CommitEdit, RefusalText);
        SqlText.ContextMenuOpening += OnEditorMenuOpening;
        SqlText.TextChanged += OnTextChanged;
        SqlText.Model.SelectionsChanged += (_, _) => EditorStatusChanged?.Invoke(this, EventArgs.Empty);
        SetToolEnabled(FormatQueryButton, SqlText.CanFormat);
        SqlText.FilesDropped += (_, paths) => OpenFilesRequested?.Invoke(this, paths);
        SqlText.VimStatusChanged += (_, _) => ShowVimStatus();
        SqlText.VimCommand += OnVimCommand;
        ShowVimStatus();
        if (rolledBack)
        {
            RolledBackBar.Title = Strings.Get("RolledBackTitle");
            RolledBackBar.Message = Strings.Get("RolledBackMessage");
            RolledBackBar.Visibility = Visibility.Visible;
            RolledBackBar.IsOpen = true;
        }

        if (restoring)
        {
            LoadRestoredFile(fileStamp, fileUnsaved);
        }

        UpdateEditing();
        InitializeToolbarOverflow();
        InitializeDataGripKeys();
    }

    private async void LoadRestoredFile(SqlFileStamp? stamp, bool unsaved) =>
        await _model.LoadRestoredFileAsync(stamp, unsaved).ConfigureAwait(true);

    public event EventHandler? StateChanged;

    // A run the user started ended; the workspace holding the tab decides whether it notifies.
    internal event EventHandler<RunEnd>? RunEnded;

    // The tab's notification, which a later run's replaces.
    internal string NoticeKey { get; } = Guid.NewGuid().ToString("N");

    internal string? ShownDatabase => _model.ShownDatabase;

    // .sql files dropped on the editor; the workspace opens each in a tab of its own.
    public event EventHandler<IReadOnlyList<string>>? OpenFilesRequested;

    // The tab wrote its file, for File > Open Recent.
    public event EventHandler<string>? FileSaved;

    // Share result... on the grid's menu and Share query... on the editor's; the workspace opens the sheet.
    public event EventHandler<ShareKind>? ShareRequested;

    public event EventHandler? ExportRequested;

    // The history kept a run of this tab, so a history pane reads it again.
    public event EventHandler? HistoryRecorded;

    // Save query... on the editor's menu; the workspace asks its name and folder.
    public event EventHandler? SaveQueryRequested;

    // The toolbar's New console; the workspace opens another query tab beside this one.
    internal event EventHandler? NewConsoleRequested;

    internal event EventHandler? HistoryRequested;

    internal event EventHandler? SettingsRequested;

    // The toolbar's Services button; the workspace shows its Services tool window.
    internal event EventHandler? ServicesRequested;

    // Explain, Review or Optimize with AI on the editor's menu, or Fix with AI on a refused run; the workspace asks.
    internal event EventHandler<AssistantRequest>? AssistantRequested;

    // Set by the workspace: whether its assistant may be asked now, which the AI commands follow.
    internal Func<bool> AssistantReady { get; set; } = static () => false;

    // :q, :tabnext, :tabprevious, gt and gT from Vim; the workspace closes or selects the tab.
    internal event EventHandler<VimExCommand>? TabCommandRequested;

    // Set by the workspace: the tabs in its strip, which Vim's tab counts are measured against.
    internal Func<int> TabCount { get; set; } = static () => 0;

    // The database the tab runs in; null for the connection's.
    internal string? Database => _model.Database;

    // Set by the workspace that holds the tab: only a saved connection keeps queries.
    public bool CanSaveQuery { get; set; }

    public string Title => _model.Title;

    // The rename box's placeholder, and a number no new tab may take while a typed name hides it.
    public string AutomaticTitle => _model.AutomaticTitle;

    public bool CanRename => _model.CanRename;

    public TabKind Kind => _model.Kind;

    public bool IsRunning => _model.IsRunning;

    public TransactionState Transaction => _model.Transaction;

    public bool HasUnsavedChanges => _model.HasUnsavedChanges;

    public string? FilePath => _model.FilePath;

    // The header's mark: the text differs from the tab's file.
    public bool IsDirty => _model.IsDirty;

    // The workspace that holds the tab, in the tree while its window shows it, so a close can ask from it.
    internal FrameworkElement? DialogOwner { get; set; }

    public SqlEditor? Editor => SqlText;

    public DataGridView? Grid => Results.GridView;

    public bool? WrapsText => _model.WrapsText;

    public void SetWrapsText(bool wraps)
    {
        Results.WrapsText = wraps;
        _model.SetWrapsText(wraps);
    }

    public bool GridIsTarget => _target == EditTarget.Grid && Results.ShowsGrid;

    // The rows Find and the highlight rules reach; a query tab's rules last as long as the tab.
    internal ResultsPane FindableResults => Results;

    GridRowsClipboard? ITabContent.GridRows => Results.ShowsGrid ? _rows : null;

    public bool CanUndoEdit => _model.CanUndoRows;

    public bool CanRedoEdit => _model.CanRedoRows;

    public void UndoEdit() => _model.UndoRows();

    public void RedoEdit() => _model.RedoRows();

    public TextBox? MessagesTarget => _target == EditTarget.Messages ? Results.ShownText : null;

    internal ResultsPane ResultsView => Results;

    // A share sends the rows as the server holds them, so it waits for the result's edits to be saved or dropped.
    internal bool HasPendingRows => _model.HasPendingRows;

    // The caret, the line ending or the transaction moved; the workspace's status bar reads them again.
    internal event EventHandler? EditorStatusChanged;

    internal string CaretLabel
    {
        get
        {
            var (line, column) = SqlText.Document.GetPosition(SqlText.Model.Primary.Active);
            return $"{line + 1}:{column + 1}";
        }
    }

    internal string LineEndingLabel => SqlText.Document.LineEnding switch
    {
        TablePro.Editor.Model.LineEnding.Lf => "LF",
        TablePro.Editor.Model.LineEnding.Cr => "CR",
        _ => "CRLF",
    };

    internal string EncodingLabel => EncodingName(_encoding);

    internal string IndentLabel => SqlText.Model.Options.InsertSpaces
        ? Strings.Format("ConsoleStatusSpaces", SqlText.Model.Options.TabSize)
        : Strings.Format("ConsoleStatusTabs", SqlText.Model.Options.TabSize);

    internal string TxLabel => TxButton.Label;

    // The SQL whose results the grid shows.
    internal string? LastStatement => _model.LastStatement;

    // The selection, else the whole editor, as Run takes it.
    internal string QueryToShare =>
        SqlText.Model.GetSelectedText() is var selected && !string.IsNullOrWhiteSpace(selected) ? selected : SqlText.Text;

    string IQueryTabView.SelectedText => SqlText.Model.GetSelectedText();

    int? IQueryTabView.SelectedTextStart =>
        SqlText.Model.Selections.Where(selection => !selection.IsEmpty).ToList() is [var only] ? only.Start : null;

    string IQueryTabView.WholeText => SqlText.Text;

    string IQueryTabView.DocumentText => SqlText.Document.Snapshot();

    int IQueryTabView.Caret => SqlText.Model.Primary.Active;

    IReadOnlyList<int> IQueryTabView.FoldedLines => SqlText.FoldedLines;

    string IQueryTabView.TimedOutMessage => Strings.Get("StatusTimedOut");

    string IQueryTabView.WordError(CoreError failure) => Strings.Error(failure);

    public async void Run() => await _model.RunAsync().ConfigureAwait(true);

    public async void RunStatement() => await _model.RunStatementAsync().ConfigureAwait(true);

    public void Stop() => _model.Stop();

    public void FocusContent() => SqlText.Focus(FocusState.Programmatic);

    public void Rename(string name) => _model.Rename(name);

    // Null with no statement at the caret, which the status line then says.
    internal string? AssistantStatement()
    {
        var statement = _model.AssistantStatement();
        if (statement is null)
        {
            StatusText.Text = Strings.Get("StatusNoStatement");
        }

        return statement;
    }

    internal void AskAssistant(AiAction action)
    {
        if (AssistantReady() && AssistantStatement() is { } statement)
        {
            AssistantRequested?.Invoke(this, new AssistantRequest(action, statement));
        }
    }

    // The engine's EXPLAIN options, empty where it has none. Explain plan needs only these and a statement, not the
    // AI gate.
    internal IReadOnlyList<ExplainVariant> ExplainVariants() => _explainVariants;

    // Run the variant on the statement at the caret, on a connection of its own, and show the plan in the results.
    internal async void ExplainPlan(ExplainVariant variant)
    {
        ArgumentNullException.ThrowIfNull(variant);
        if (_closed || AssistantStatement() is not { } statement)
        {
            return;
        }

        // A plan that runs the statement, such as EXPLAIN ANALYZE or SQL Server's actual plan, writes what it writes.
        if (!await _model.MayExplainAsync(_share.Session.GateExplain(statement, variant)).ConfigureAwait(true) || _closed)
        {
            return;
        }

        _explainCancel?.Cancel();
        _explainCancel?.Dispose();
        var cancel = new CancellationTokenSource();
        _explainCancel = cancel;
        try
        {
            StatusText.Text = Strings.Get("StatusExplaining");
            await using var editor = await _share.Session.OpenEditorAsync(_model.Database, cancel.Token)
                .ConfigureAwait(true);
            var outcome = await QueryPlans.ExplainAsync(editor, variant, statement, cancellationToken: cancel.Token)
                .ConfigureAwait(true);
            if (cancel.IsCancellationRequested || _closed)
            {
                return;
            }

            switch (outcome)
            {
                case ExplainOutcome.Parsed parsed:
                    Results.ShowPlan(parsed.Plan, parsed.Plan.RawText);
                    break;
                case ExplainOutcome.RawText raw:
                    Results.ShowPlan(null, raw.Text);
                    break;
                case ExplainOutcome.Failed failed:
                    Results.ShowError(failed.Error);
                    break;
                case ExplainOutcome.TimedOut:
                    Results.ShowError(Strings.Get("StatusTimedOut"));
                    break;
                default:
                    break;
            }
        }
        catch (OperationCanceledException)
        {
        }
        catch (ObjectDisposedException)
        {
            // The tab closed while the plan ran, so its session is gone.
        }
        catch (TableProException exception)
        {
            if (!_closed)
            {
                Results.ShowError(exception.Error);
            }
        }
    }

    // After a run, and after the assistant's settings or the connection's policy changed.
    internal void OfferFix() =>
        Results.OfferFix(_model.LastFailure is { } failure && AssistantReady()
            ? () => AssistantRequested?.Invoke(this, new AssistantRequest(AiAction.Fix, failure.Statement, failure.Error))
            : null);

    public SessionTab Snapshot() => _model.Snapshot();

    public SessionTab WithPendingWork(SessionTab snapshot) => _model.WithPendingWork(snapshot);

    public Task<bool> ConfirmCloseAsync(bool offerSave) => _model.ConfirmCloseAsync(offerSave);

    public Task CloseAsync() => _model.CloseAsync();

    // Ctrl+S: the result's rows while the grid has focus and they edit, else the file, as Save As when there is none.
    public async Task<bool> SaveAsync()
    {
        if (GridIsTarget && _model.EditsResult)
        {
            return await _model.SaveRowsAsync().ConfigureAwait(true);
        }

        // No file, or the file is gone: the model falls through to Save As, which writes UTF-8.
        var asNew = _model.FilePath is not { } path || SqlFile.Stamp(path) is null;
        var saved = await _model.SaveAsync().ConfigureAwait(true);
        if (saved && asNew)
        {
            AdoptEncoding(SqlFileEncoding.Utf8);
        }

        return saved;
    }

    public async Task<bool> SaveAsAsync()
    {
        var saved = await _model.SaveAsAsync().ConfigureAwait(true);
        if (saved)
        {
            AdoptEncoding(SqlFileEncoding.Utf8);
        }

        return saved;
    }

    private void AdoptEncoding(SqlFileEncoding encoding)
    {
        _encoding = encoding;

        // The workspace's status bar reads EncodingLabel again on this, even when it did not move.
        EditorStatusChanged?.Invoke(this, EventArgs.Empty);
    }

    // As the tab shows or its window activates.
    public Task CheckDiskAsync() => _model.CheckDiskAsync();

    void IQueryTabView.SelectStatement(int start, int length)
    {
        SqlText.Model.SetSelection(start + length, start);
        SqlText.EnsureCaretVisible();
    }

    void IQueryTabView.ShowNoStatement() => StatusText.Text = Strings.Get("StatusNoStatement");

    // Text typed after the run can make the document shorter than the place the server named.
    void IQueryTabView.ShowErrorPosition(int offset)
    {
        Results.OfferGoToError(() =>
        {
            SqlText.GoTo(Math.Min(offset, SqlText.Document.Length));
            SqlText.Focus(FocusState.Programmatic);
        });
    }

    // The gutter keeps a mark per statement line across runs, as DataGrip does; the diagnostic is the
    // last run's alone, so a run with no placed failure clears it.
    void IQueryTabView.ShowRunMarks(IReadOnlyList<RunMark> marks, int? errorOffset, string? errorMessage)
    {
        if (_closed)
        {
            return;
        }

        foreach (var mark in marks)
        {
            var offset = Math.Clamp(mark.Offset, 0, SqlText.Document.Length);
            SqlText.MarkExecuted(SqlText.Document.GetLineFromOffset(offset), mark.Elapsed, mark.Succeeded);
        }

        if (errorOffset is { } at && errorMessage is not null)
        {
            var start = Math.Clamp(at, 0, SqlText.Document.Length);
            SqlText.SetDiagnostics([new EditorDiagnostic(start, ErrorWordLength(start), errorMessage)]);
        }
        else
        {
            SqlText.ClearDiagnostics();
        }
    }

    // The squiggle underlines the word the server named, or one character where it named punctuation.
    private int ErrorWordLength(int start)
    {
        var text = SqlText.Document.Snapshot();
        var end = start;
        while (end < text.Length && (char.IsLetterOrDigit(text[end]) || text[end] == '_'))
        {
            end++;
        }

        return Math.Max(1, end - start);
    }

    void IQueryTabView.ShowRefused() => Results.ShowError(Strings.Get("Error_driver_read_only"));

    void IQueryTabView.ShowTransactionLost() => Results.ShowError(Strings.Get("TransactionLost"));

    void IQueryTabView.ShowSortedHeld(long rows) => StatusText.Text = Strings.Format("StatusSortedHeld", rows);

    void IQueryTabView.ShowTransaction(TransactionState state, bool changed, bool canCommit)
    {
        ShowTx(state, canCommit);
        if (!WorkspaceNotices.Holds(state))
        {
            TransactionBar.IsOpen = false;
            return;
        }

        TransactionBar.Severity = state == TransactionState.Failed ? InfoBarSeverity.Error : InfoBarSeverity.Warning;
        TransactionBar.Title = Strings.Get(state == TransactionState.Failed ? "TransactionFailedTitle" : "TransactionOpenTitle");
        TransactionBar.Message = Strings.Get(state == TransactionState.Failed ? "TransactionFailedMessage" : "TransactionOpenMessage");
        CommitButton.Visibility = canCommit ? Visibility.Visible : Visibility.Collapsed;
        if (changed || !TransactionBar.IsOpen)
        {
            // Narrator reads an InfoBar when it opens, not when its text changes.
            TransactionBar.IsOpen = false;
            TransactionBar.IsOpen = true;
        }
    }

    void IQueryTabView.ShowRunning(bool running)
    {
        SetToolEnabled(RunButton, !running && !_model.IsSavingRows);
        SetToolEnabled(StopButton, running);
    }

    // A disabled tool dims past the template's own dimming, as DataGrip's toolbar reads.
    private static void SetToolEnabled(AppBarButton button, bool enabled)
    {
        button.IsEnabled = enabled;
        button.Opacity = enabled ? 1 : 0.45;
    }

    // Cancel is the answer Enter gives, and every statement shows in full, as the Linux app asks.
    async Task<bool> IQueryTabView.ConfirmWritesAsync(RunGate gate, string connection)
    {
        var count = gate.Confirm.Count;
        var message = Strings.Plural(gate.Destructive ? "ConfirmRunDestructive" : "ConfirmRunWrite", count, connection, count);
        var content = new StackPanel { Spacing = 12 };
        content.Children.Add(new TextBlock { Text = message, TextWrapping = TextWrapping.Wrap });
        var statements = new TextBlock
        {
            Text = string.Join("\n\n", gate.Confirm),
            FontFamily = new FontFamily("Cascadia Mono, Consolas, Courier New"),
            TextWrapping = TextWrapping.Wrap,
            IsTextSelectionEnabled = true,
        };
        AutomationProperties.SetAutomationId(statements, "ConfirmRunStatements");
        content.Children.Add(statements);
        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            RequestedTheme = ActualTheme,
            Title = Strings.Plural("ConfirmRunTitle", count, count),
            Content = new ScrollViewer { Content = content, MaxHeight = 480 },
            PrimaryButtonText = Strings.Get("ConfirmRunButton"),
            CloseButtonText = Strings.Get("Cancel"),
            DefaultButton = ContentDialogButton.Close,
        };
        return await WindowDialogs.ShowAsync(dialog, this).ConfigureAwait(true) == ContentDialogResult.Primary;
    }

    async Task<bool> IQueryTabView.ConfirmRollBackAsync()
    {
        var dialog = new ContentDialog
        {
            XamlRoot = XamlRoot,
            RequestedTheme = ActualTheme,
            Title = Strings.Get("RollBackTitle"),
            Content = Strings.Get("RollBackMessage"),
            PrimaryButtonText = Strings.Get("RollBackButtonText"),
            CloseButtonText = Strings.Get("Cancel"),
            DefaultButton = ContentDialogButton.Close,
        };
        return await WindowDialogs.ShowAsync(dialog, this).ConfigureAwait(true) == ContentDialogResult.Primary;
    }

    void IQueryTabView.CloseEditor()
    {
        _closed = true;
        _explainCancel?.Cancel();
        _explainCancel?.Dispose();
        _explainCancel = null;
        SqlText.Dispose();
    }

    void IQueryFileView.ReplaceText(string text)
    {
        SqlText.Text = text;
        // The old text's marks and diagnostics name offsets this text does not have.
        SqlText.ClearExecutionMarks();
        SqlText.ClearDiagnostics();
        // A reload and a restored file both land here with the file's text; its encoding is the
        // file's own again, read off the UI thread since the file can be large.
        if (_model.FilePath is { } path)
        {
            _ = RefreshEncodingAsync(path);
        }
    }

    private async Task RefreshEncodingAsync(string path)
    {
        var read = await Task.Run(() => SqlFile.TryRead(path)).ConfigureAwait(true);
        if (!_closed && read is not null && _model.FilePath == path)
        {
            AdoptEncoding(read.Format.Encoding);
        }
    }

    // The picker belongs to the window the tab is in, which a tab window has its own of.
    async Task<string?> IQueryFileView.PickSavePathAsync(string suggestedName, string? folder)
    {
        if (Owner.XamlRoot is not { } root)
        {
            return null;
        }

        var picker = new FileSavePicker(root.ContentIslandEnvironment.AppWindowId)
        {
            SuggestedFileName = suggestedName,
            DefaultFileExtension = ".sql",
        };
        if (folder is not null && Directory.Exists(folder))
        {
            picker.SuggestedFolder = folder;
        }
        else
        {
            picker.SuggestedStartLocation = PickerLocationId.DocumentsLibrary;
        }

        picker.FileTypeChoices.Add(Strings.Get("SqlFileType"), [".sql", ".psql", ".pgsql"]);
        var result = await picker.PickSaveFileAsync();
        return result?.Path;
    }

    Task<SaveBeforeClose> IQueryFileView.AskSaveBeforeCloseAsync(string tab, bool offerSave) =>
        RowEditDialogs.AskSaveBeforeCloseAsync(Owner, tab, offerSave);

    // Cancel is the answer Enter gives, since both others drop one side's text.
    async Task<SaveOverChange> IQueryFileView.AskSaveOverChangeAsync(string path)
    {
        var dialog = new ContentDialog
        {
            RequestedTheme = Owner.ActualTheme,
            Title = Strings.Format("FileChangedSaveTitle", Path.GetFileName(path)),
            Content = new TextBlock { Text = Strings.Get("FileChangedSaveMessage"), TextWrapping = TextWrapping.Wrap },
            PrimaryButtonText = Strings.Get("FileChangedSaveOverwrite"),
            SecondaryButtonText = Strings.Get("FileChangedSaveReload"),
            CloseButtonText = Strings.Get("Cancel"),
            DefaultButton = ContentDialogButton.Close,
        };
        return await WindowDialogs.ShowAsync(dialog, Owner).ConfigureAwait(true) switch
        {
            ContentDialogResult.Primary => SaveOverChange.Overwrite,
            ContentDialogResult.Secondary => SaveOverChange.Reload,
            _ => SaveOverChange.Cancel,
        };
    }

    void IQueryFileView.ShowDiskChange(DiskChange change)
    {
        if (change == DiskChange.None)
        {
            FileBar.IsOpen = false;
            return;
        }

        var gone = change == DiskChange.Gone;
        var reopen = change != _diskChange || !FileBar.IsOpen;
        _diskChange = change;
        FileBar.Title = Strings.Get(gone ? "FileGoneTitle" : "FileChangedTitle");
        FileBar.Message = Strings.Format(
            gone ? "FileGoneMessage" : "FileChangedMessage",
            Path.GetFileName(_model.FilePath));
        FileBarButton.Content = Strings.Get(gone ? "FileGoneSaveAs" : "FileChangedReload");
        if (reopen)
        {
            // Narrator reads an InfoBar when it opens, not when its text changes.
            FileBar.IsOpen = false;
            FileBar.IsOpen = true;
        }
    }

    Task IQueryFileView.ShowSaveFailedAsync(string path, Exception failure) => ShowFileFailedAsync(
        Strings.Format("FileSaveFailedTitle", Path.GetFileName(path)),
        failure is SqlFileEncodingException encoding
            ? Strings.Format("FileEncodingFailedMessage", encoding.Character, EncodingName(encoding.FileEncoding))
            : failure.Message);

    Task IQueryFileView.ShowReloadFailedAsync(string path, Exception failure) =>
        ShowFileFailedAsync(Strings.Format("FileReloadFailedTitle", Path.GetFileName(path)), failure.Message);

    bool IResultEditView.HasOpenEdit => Results.GridView.IsEditing;

    void IResultEditView.ShowEdits() => UpdateEditing();

    void IResultEditView.ShowSaving(bool saving)
    {
        SetToolEnabled(RunButton, !saving && !_model.IsRunning);
        StatusText.Text = saving ? Strings.Get("StatusSaving") : _resultsStatus;
    }

    void IResultEditView.ShowEditRefusal(EditRefusal refusal) => ShowRefusal(refusal);

    void IResultEditView.ShowSaveCancelled() => StatusText.Text = Strings.Get("SaveCancelled");

    bool IResultEditView.CommitOpenEdit() => Results.GridView.CommitEdit();

    void IResultEditView.FocusRow(int row)
    {
        var grid = Results.GridView;
        var column = Math.Max(0, grid.FocusedColumn);
        grid.FocusCell(row, column);
        grid.ScrollIntoView(row, column);
    }

    Task<bool> IResultEditView.ConfirmDiscardForReplaceAsync(ResultReplacement reason) =>
        RowEditDialogs.ConfirmReloadAsync(Owner, Strings.Get(reason switch
        {
            ResultReplacement.Sort => "ReloadDiscardSort",
            ResultReplacement.Database => "ResultEditDiscardDatabase",
            _ => "ResultEditDiscardRun",
        }));

    Task<bool> IResultEditView.ConfirmDiscardAsync() => RowEditDialogs.ConfirmDiscardAsync(Owner);

    Task<SaveBeforeClose> IResultEditView.AskSaveBeforeCloseAsync(string tab, bool offerSave) =>
        RowEditDialogs.AskSaveBeforeCloseAsync(Owner, tab, offerSave);

    Task<bool> IResultEditView.ConfirmDeleteAsync(string table, int rows) =>
        RowEditDialogs.ConfirmDeleteAsync(Owner, table, rows);

    Task<bool> IResultEditView.ConfirmPasteAsync(long rows) => RowEditDialogs.ConfirmPasteAsync(Owner, rows);

    Task<bool> IResultEditView.ConfirmSaveAsync(string connection, IReadOnlyList<PlannedStatement> statements) =>
        RowEditDialogs.ConfirmSaveAsync(Owner, connection, statements);

    Task IResultEditView.ShowPreviewAsync(IReadOnlyList<PlannedStatement> statements, CoreError? failure) =>
        RowEditDialogs.ShowPreviewAsync(Owner, statements, failure is null ? null : Strings.Error(failure));

    Task IResultEditView.ShowSaveFailedAsync(CoreError failure, bool incomplete) =>
        RowEditDialogs.ShowSaveFailedAsync(Owner, Strings.Error(failure), incomplete, "ResultEditSaveUnknown");

    private static string EncodingName(SqlFileEncoding encoding) => Strings.Get(encoding switch
    {
        SqlFileEncoding.Utf16LittleEndian => "SqlFileEncodingUtf16LittleEndian",
        SqlFileEncoding.Utf16BigEndian => "SqlFileEncodingUtf16BigEndian",
        SqlFileEncoding.Utf32LittleEndian => "SqlFileEncodingUtf32LittleEndian",
        SqlFileEncoding.Utf32BigEndian => "SqlFileEncodingUtf32BigEndian",
        SqlFileEncoding.Latin1 => "SqlFileEncodingLatin1",
        _ => "SqlFileEncodingUtf8",
    });

    private FrameworkElement Owner => DialogOwner ?? this;

    private async Task ShowFileFailedAsync(string title, string message)
    {
        var dialog = new ContentDialog
        {
            RequestedTheme = Owner.ActualTheme,
            Title = title,
            Content = new TextBlock { Text = message, TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true },
            CloseButtonText = Strings.Get("Close"),
            DefaultButton = ContentDialogButton.Close,
        };
        await WindowDialogs.ShowAsync(dialog, Owner).ConfigureAwait(true);
    }

    private void OnModelStateChanged()
    {
        AutomationProperties.SetName(SqlText, Strings.Format("EditorName", _model.Title));
        ShowDatabase();
        UpdateEditing();
        OfferFix();
        StateChanged?.Invoke(this, EventArgs.Empty);
    }

    // Once per burst of typing, since a file tab tells its unsaved state by comparing its whole text.
    private void OnTextChanged(object? sender, EventArgs e)
    {
        if (_editQueued || _closed || _model.FilePath is null)
        {
            return;
        }

        _editQueued = DispatcherQueue.TryEnqueue(Microsoft.UI.Dispatching.DispatcherQueuePriority.Low, () =>
        {
            _editQueued = false;
            if (!_closed)
            {
                _model.TextEdited();
            }
        });
    }

    private void ShowDatabase()
    {
        if (!_model.ShowsDatabases)
        {
            SetToolIntended(DatabaseButton, false);
            UpdateToolbarOverflow();
            return;
        }

        var schemas = _share.Session.Layout == DatabaseLayout.AsSchemas;
        var name = _model.ShownDatabase ?? Strings.Get(schemas ? "QuerySchemaNone" : "QueryDatabaseNone");
        DatabaseButton.Label = name;
        AutomationProperties.SetName(
            DatabaseButton,
            Strings.Format(schemas ? "QuerySchemaButtonName" : "QueryDatabaseButtonName", name));
        ToolTipService.SetToolTip(
            DatabaseButton,
            Strings.Get(schemas ? "QuerySchemaButtonTip" : "QueryDatabaseButtonTip"));
        DatabaseButton.IsEnabled = _model.CanPickDatabase;
        SetToolIntended(DatabaseButton, true);
        UpdateToolbarOverflow();
    }

    // Built each time it opens, since a menu keeps the window it first opened in and a tab can move to another.
    private async void OnDatabase(object sender, RoutedEventArgs e)
    {
        if (_listingDatabases)
        {
            return;
        }

        _listingDatabases = true;
        DatabaseChoices? choices;
        try
        {
            choices = await _model.GetDatabaseChoicesAsync().ConfigureAwait(true);
        }
        finally
        {
            _listingDatabases = false;
        }

        if (choices is null || !_model.CanPickDatabase || XamlRoot is null)
        {
            return;
        }

        var schemas = _share.Session.Layout == DatabaseLayout.AsSchemas;
        var menu = new MenuFlyout { Placement = FlyoutPlacementMode.BottomEdgeAlignedLeft };
        if (choices.UserDatabases.Count > 0 && choices.SystemDatabases.Count > 0)
        {
            menu.Items.Add(SectionItem(schemas ? "QuerySchemaUserSection" : "QueryDatabaseUserSection"));
        }

        AddDatabases(menu, choices.UserDatabases, choices.Current);
        if (choices.SystemDatabases.Count > 0)
        {
            if (menu.Items.Count > 0)
            {
                menu.Items.Add(new MenuFlyoutSeparator());
                menu.Items.Add(SectionItem(schemas ? "QuerySchemaSystemSection" : "QueryDatabaseSystemSection"));
            }

            AddDatabases(menu, choices.SystemDatabases, choices.Current);
        }

        if (choices.UserDatabases.Count == 0 && choices.SystemDatabases.Count == 0)
        {
            menu.Items.Add(new MenuFlyoutItem
            {
                Text = Strings.Get(schemas ? "QuerySchemaEmpty" : "QueryDatabaseEmpty"),
                IsEnabled = false,
            });
        }

        menu.Items.Add(new MenuFlyoutSeparator());
        var refresh = new MenuFlyoutItem
        {
            Text = Strings.Get(schemas ? "QuerySchemaRefresh" : "QueryDatabaseRefresh"),
            Icon = new SymbolIcon(Symbol.Refresh),
        };
        AutomationProperties.SetAutomationId(refresh, "QuerySchemaRefresh");
        refresh.Click += async (_, _) =>
        {
            try
            {
                await _share.Session.RefreshSchemasAsync().ConfigureAwait(true);
            }
            catch (TableProException exception)
            {
                Results.ShowError(exception.Error);
                return;
            }

            OnDatabase(sender, e);
        };
        menu.Items.Add(refresh);

        // A command in the bar's overflow has no place of its own on screen, so its menu opens at the bar.
        menu.ShowAt(DatabaseButton.IsInOverflow ? Commands : DatabaseButton);
    }

    private void AddDatabases(MenuFlyout menu, IReadOnlyList<string> names, string? current)
    {
        foreach (var name in names)
        {
            var item = new RadioMenuFlyoutItem
            {
                Text = name,
                GroupName = "QueryDatabase",
                IsChecked = name == current,
            };
            item.Click += async (_, _) => await _model.PickDatabaseAsync(name).ConfigureAwait(true);
            menu.Items.Add(item);
        }
    }

    private void OnFileBarClosed(InfoBar sender, object args) => _model.DiskChangeDismissed();

    private async void OnFileBarAction(object sender, RoutedEventArgs e)
    {
        if (_diskChange == DiskChange.Gone)
        {
            await SaveAsAsync().ConfigureAwait(true);
        }
        else
        {
            await _model.ReloadAsync().ConfigureAwait(true);
        }
    }

    // A section head in the schema picker, as DataGrip heads its user and system schemas.
    private static MenuFlyoutItem SectionItem(string text) =>
        new() { Text = Strings.Get(text), IsEnabled = false };

    // The Tx indicator and the toolbar's Commit/Roll back follow the transaction this console holds.
    private void ShowTx(TransactionState state, bool canCommit)
    {
        var word = Strings.Get(state switch
        {
            TransactionState.InTransaction => "TxOpen",
            TransactionState.Failed => "TxFailed",
            TransactionState.Unknown => "TxUnknown",
            _ => "TxIdle",
        });
        TxButton.Label = _share.Session.EngineId == "oracle" && !WorkspaceNotices.Holds(state)
            ? Strings.Get("TxManualLabel")
            : Strings.Format("TxLabel", word);
        AutomationProperties.SetName(TxButton, TxButton.Label);
        var held = WorkspaceNotices.Holds(state);
        SetToolEnabled(CommitToolbarButton, held && canCommit);
        SetToolEnabled(RollbackToolbarButton, held);
        EditorStatusChanged?.Invoke(this, EventArgs.Empty);
        UpdateToolbarOverflow();
    }

    private void OnTx(object sender, RoutedEventArgs e)
    {
        var menu = new MenuFlyout { Placement = FlyoutPlacementMode.BottomEdgeAlignedLeft };
        if (WorkspaceNotices.Holds(_model.Transaction))
        {
            var commit = new MenuFlyoutItem
            {
                Text = Strings.Get("TxMenuCommit"),
                Icon = new SymbolIcon(Symbol.Accept),
                IsEnabled = _model.Transaction != TransactionState.Failed,
            };
            AutomationProperties.SetAutomationId(commit, "TxMenuCommit");
            commit.Click += OnCommit;
            menu.Items.Add(commit);
            var rollBack = new MenuFlyoutItem
            {
                Text = Strings.Get("TxMenuRollBack"),
                Icon = new SymbolIcon(Symbol.Undo),
            };
            AutomationProperties.SetAutomationId(rollBack, "TxMenuRollBack");
            rollBack.Click += OnRollBack;
            menu.Items.Add(rollBack);
        }
        else
        {
            menu.Items.Add(new MenuFlyoutItem { Text = Strings.Get("TxMenuNone"), IsEnabled = false });
        }

        if (_share.Session.EngineId == "oracle")
        {
            menu.Items.Add(new MenuFlyoutSeparator());
            menu.Items.Add(new RadioMenuFlyoutItem
            {
                Text = Strings.Get("TxMenuManual"),
                GroupName = "TxMode",
                IsChecked = true,
            });
            menu.Items.Add(new RadioMenuFlyoutItem
            {
                Text = Strings.Get("TxMenuAuto"),
                GroupName = "TxMode",
                IsEnabled = false,
            });
        }

        menu.ShowAt(TxButton.IsInOverflow ? Commands : TxButton);
    }

    private void OnExplain(object sender, RoutedEventArgs e)
    {
        if (_explainVariants is [var only])
        {
            ExplainPlan(only);
            return;
        }

        var menu = new MenuFlyout { Placement = FlyoutPlacementMode.BottomEdgeAlignedLeft };
        foreach (var variant in _explainVariants)
        {
            var item = new MenuFlyoutItem { Text = ExplainLabel(variant) };
            item.Click += (_, _) => ExplainPlan(variant);
            menu.Items.Add(item);
        }

        menu.ShowAt(ExplainButton.IsInOverflow ? Commands : ExplainButton);
    }

    private void OnNewConsole(object sender, RoutedEventArgs e) =>
        NewConsoleRequested?.Invoke(this, EventArgs.Empty);

    private void OnHistoryToolbar(object sender, RoutedEventArgs e) =>
        HistoryRequested?.Invoke(this, EventArgs.Empty);

    private void OnConsoleSettings(object sender, RoutedEventArgs e) =>
        SettingsRequested?.Invoke(this, EventArgs.Empty);

    // DataGrip's Playground switcher: a fresh console, or this console's SQL in a new one.
    private void OnPlayground(object sender, RoutedEventArgs e)
    {
        var menu = new MenuFlyout { Placement = FlyoutPlacementMode.BottomEdgeAlignedLeft };
        var fresh = new MenuFlyoutItem { Text = Strings.Get("PlaygroundNew"), Icon = new SymbolIcon(Symbol.Add) };
        fresh.Click += OnNewConsole;
        menu.Items.Add(fresh);
        menu.ShowAt(PlaygroundButton.IsInOverflow ? Commands : PlaygroundButton);
    }

    private void OnServices(object sender, RoutedEventArgs e) =>
        ServicesRequested?.Invoke(this, EventArgs.Empty);

    private async void OnCommit(object sender, RoutedEventArgs e) =>
        await CommitTransactionAsync().ConfigureAwait(true);

    private async void OnRollBack(object sender, RoutedEventArgs e) =>
        await RollBackTransactionAsync().ConfigureAwait(true);

    // The Services panel ends this console's transaction through the same path as its toolbar.
    internal async Task CommitTransactionAsync()
    {
        var held = WorkspaceNotices.Holds(_model.Transaction);
        await _model.CommitAsync().ConfigureAwait(true);
        if (held && !WorkspaceNotices.Holds(_model.Transaction))
        {
            ShowTxToast(Strings.Get("TxCommittedToast"));
        }
    }

    internal async Task RollBackTransactionAsync()
    {
        var held = WorkspaceNotices.Holds(_model.Transaction);
        await _model.RollBackAsync().ConfigureAwait(true);
        // A cancelled confirmation leaves the transaction held, so no toast follows it.
        if (held && !WorkspaceNotices.Holds(_model.Transaction))
        {
            ShowTxToast(Strings.Get("TxRolledBackToast"));
        }
    }

    private Microsoft.UI.Dispatching.DispatcherQueueTimer? _txToastTimer;

    private void ShowTxToast(string message)
    {
        StatusText.Text = message;
        TxToastBar.Title = message;
        TxToastBar.Visibility = Visibility.Visible;
        // Narrator reads an InfoBar when it opens, not when its text changes.
        TxToastBar.IsOpen = false;
        TxToastBar.IsOpen = true;
        _txToastTimer ??= DispatcherQueue.CreateTimer();
        _txToastTimer.Stop();
        _txToastTimer.Interval = TimeSpan.FromSeconds(4);
        _txToastTimer.IsRepeating = false;
        _txToastTimer.Tick -= OnTxToastTick;
        _txToastTimer.Tick += OnTxToastTick;
        _txToastTimer.Start();
    }

    private void OnTxToastTick(Microsoft.UI.Dispatching.DispatcherQueueTimer sender, object args)
    {
        TxToastBar.IsOpen = false;
        TxToastBar.Visibility = Visibility.Collapsed;
    }

    // Built when asked for, since a menu keeps the window it first opened in and a tab can move to another.
    private void OnGridContextRequested(UIElement sender, ContextRequestedEventArgs args)
    {
        var grid = Results.GridView;
        // The editor's TextBox shows its own menu; a right-click on another cell keeps the edit first.
        if (grid.IsEditing && (grid.IsInEditor(args.OriginalSource) || !grid.CommitEdit()))
        {
            return;
        }

        args.Handled = true;
        if (grid.HeaderColumnOf(args.OriginalSource) >= 0)
        {
            // A header's menu holds what is the whole grid's, not a cell's.
            var header = new MenuFlyout();
            header.Items.Add(GridMenus.CopyColumnName(grid, grid.HeaderColumnOf(args.OriginalSource)));
            header.Items.Add(GridMenus.WrapText(this));
            GridMenus.Show(header, grid, args);
            return;
        }

        // Rows still arriving would be exported or shared as if they were all of them.
        var finished = !IsRunning && Results.ShownSet is { IsFinished: true };
        var menu = new MenuFlyout();
        if (_model.EditsResult)
        {
            AddEditItems(menu, grid.FocusedRow, grid.FocusedColumn);
        }

        GridMenus.AddCopies(menu, grid, _rows);
        if (_model.EditsResult && !Results.ViewTransformed)
        {
            menu.Items.Add(GridMenus.Paste(_rows));
        }

        GridMenus.AddViewItems(menu, Results);
        menu.Items.Add(Results.HighlightMenu());
        menu.Items.Add(new MenuFlyoutSeparator());
        menu.Items.Add(GridMenus.Item("GridMenuExport", finished, () => ExportRequested?.Invoke(this, EventArgs.Empty)));
        menu.Items.Add(GridMenus.Item(
            "ShareResultCommand",
            finished && !HasPendingRows,
            () => ShareRequested?.Invoke(this, ShareKind.Result),
            Symbol.Share));
        GridMenus.Show(menu, grid, args);
    }

    // As a table tab's menu: a row marked for delete offers only to keep it, as macOS does.
    private void AddEditItems(MenuFlyout menu, int row, int column)
    {
        var canEditCell = _model.CanEditResult && !Results.ViewTransformed && Results.GridView.RowCount > 0;
        if (Results.GridView.RowCount > 0 && !Results.ViewTransformed && _model.IsDeleted(row))
        {
            menu.Items.Add(GridMenus.Item(
                "GridMenuUndoDelete", _model.CanEditResult, () => ShowRefusal(_model.RestoreRows(SelectedRows()))));
        }
        else
        {
            menu.Items.Add(GridMenus.Item(
                "GridMenuEdit", canEditCell, () => Results.GridView.BeginEdit()));
            menu.Items.Add(GridMenus.Item(
                "GridMenuEditValue", canEditCell,
                async () => await EditValueAsync(row, column).ConfigureAwait(true)));
            var setValue = new MenuFlyoutSubItem
            {
                Text = Strings.Get("GridMenuSetValue"),
                IsEnabled = canEditCell,
            };
            setValue.Items.Add(ValueItem("GridMenuEmpty", row, column, CellValueKind.Empty));
            setValue.Items.Add(ValueItem("GridMenuNull", row, column, CellValueKind.Null));
            setValue.Items.Add(ValueItem("GridMenuDefault", row, column, CellValueKind.Default));
            setValue.Items.Add(new MenuFlyoutSeparator());
            setValue.Items.Add(GridMenus.Item("GridMenuNow", canEditCell, () => SetCellText(row, column, NowText())));
            setValue.Items.Add(GridMenus.Item(
                "GridMenuLoadFile", canEditCell,
                async () => await LoadFileIntoCellAsync(row, column).ConfigureAwait(true)));
            menu.Items.Add(setValue);
            menu.Items.Add(new MenuFlyoutSeparator());
            menu.Items.Add(GridMenus.Item("GridMenuAddRow", CanAddRow, AddRow));
            menu.Items.Add(GridMenus.Item("GridMenuDuplicate", CanChangeRows, DuplicateRows));
            menu.Items.Add(GridMenus.Item("GridMenuDelete", CanChangeRows, DeleteRows));
        }

        menu.Items.Add(GridMenus.Revert(
            _model.CanUndoRows, _model.UndoRows, _model.CanDiscardRows, () => _model.DiscardRowsAsync()));
        menu.Items.Add(new MenuFlyoutSeparator());
    }

    // NOW as the value itself, read by the core as a typed timestamp when the change saves.
    private static string NowText() =>
        DateTime.Now.ToString("yyyy-MM-dd HH:mm:ss", System.Globalization.CultureInfo.InvariantCulture);

    private void SetCellText(int row, int column, string text) =>
        ShowRefusal(_model.CommitEdit(row, column, text));

    private async Task EditValueAsync(int row, int column)
    {
        if (_model.StartEdit(row, column, out var text) is { } refusal)
        {
            ShowRefusal(refusal);
            return;
        }

        var name = column < Results.Columns.Count ? Results.Columns[column].Name : string.Empty;
        await CellValueEditor.ShowAsync(
            this,
            Strings.Format("ValueEditorTitle", name),
            text,
            value => _model.CommitEdit(row, column, value) is { } failed
                ? RefusalText(failed) ?? Strings.Get("EditCellReadOnly")
                : null).ConfigureAwait(true);
        UpdateEditing();
    }

    private async Task LoadFileIntoCellAsync(int row, int column)
    {
        var (text, error) = await CellValueEditor.LoadTextFileAsync(this).ConfigureAwait(true);
        if (error is not null)
        {
            Results.ShowNotice(error);
        }
        else if (text is not null)
        {
            SetCellText(row, column, text);
        }
    }

    private MenuFlyoutItem ValueItem(string text, int row, int column, CellValueKind kind) =>
        GridMenus.Item(
            text, _model.CanSetValue(row, column, kind), () => ShowRefusal(_model.SetValue(row, column, kind)));

    public bool CanDiscardRows => _model.CanDiscardRows;

    public bool CanPreviewRows => _model.CanPreviewRows;

    public bool CanAddRow => _model.CanEditResult && !Results.ViewTransformed;

    // Duplicate and Delete act on the rows the selection touches.
    public bool CanChangeRows => _model.CanEditResult && !Results.ViewTransformed && Results.GridView.RowCount > 0;

    public Task DiscardRowsAsync() => _model.DiscardRowsAsync();

    public Task PreviewRowsAsync() => _model.PreviewRowsAsync();

    // The open edit is kept first, and the new row's editor opens on the first column the server does not fill.
    public void AddRow()
    {
        if (Results.ViewTransformed)
        {
            return;
        }

        var grid = Results.GridView;
        if (!grid.CommitEdit())
        {
            return;
        }

        if (_model.AddRow(out var row) is { } refusal)
        {
            ShowRefusal(refusal);
            return;
        }

        grid.FocusCell(row, _model.FirstColumnToFill);
        // A new row is typed into, so a boolean first column opens its text box rather than toggling.
        grid.BeginTextEdit();
    }

    public void DuplicateRows()
    {
        if (Results.ViewTransformed)
        {
            return;
        }

        var grid = Results.GridView;
        if (!grid.CommitEdit())
        {
            return;
        }

        if (_model.DuplicateRows(SelectedRows(), out var last) is { } refusal)
        {
            ShowRefusal(refusal);
            return;
        }

        if (last >= 0)
        {
            var column = Math.Max(0, grid.FocusedColumn);
            grid.FocusCell(last, column);
            grid.ScrollIntoView(last, column);
        }
    }

    public void DeleteRows()
    {
        if (!Results.ViewTransformed && Results.GridView.CommitEdit())
        {
            ShowRefusal(_model.DeleteRows(SelectedRows()));
        }
    }

    private List<int> SelectedRows()
    {
        var range = Results.GridView.SelectionRange;
        return range.IsEmpty ? [] : [.. Enumerable.Range(range.FirstRow, range.RowCount)];
    }

    // An editor opening or closing counts as a change for Save and the menus.
    private void EditStateMayHaveChanged()
    {
        if (_closed)
        {
            return;
        }

        UpdateEditing();
        StateChanged?.Invoke(this, EventArgs.Empty);
    }

    // The grid swaps its edits only when they moved, since EditsChanged reads every cell again.
    private void UpdateEditing()
    {
        var grid = Results.GridView;
        if (Results.EditedData is { } edited)
        {
            var edits = _model.ResultEdits?.Snapshot() ?? GridEdits.None;
            if (!ReferenceEquals(edited.Edits, edits))
            {
                edited.Edits = edits;
                grid.EditsChanged();
                // The selection's figures and the JSON read the pending edits too.
                Results.RefreshSummary();
            }
        }

        grid.IsEditable = _model.ResultAcceptsEdits && !Results.ViewTransformed;
        var shown = _model.EditsResult ? Visibility.Visible : Visibility.Collapsed;
        EditSeparator.Visibility = shown;
        AddRowButton.Visibility = shown;
        DuplicateRowButton.Visibility = shown;
        DeleteRowsButton.Visibility = shown;
        SaveChangesButton.Visibility = shown;
        DiscardChangesButton.Visibility = shown;
        PreviewSqlButton.Visibility = shown;
        AddRowButton.IsEnabled = CanAddRow;
        DuplicateRowButton.IsEnabled = CanChangeRows;
        DeleteRowsButton.IsEnabled = CanChangeRows;
        SaveChangesButton.IsEnabled = _model.CanSaveRows;
        DiscardChangesButton.IsEnabled = _model.CanDiscardRows;
        PreviewSqlButton.IsEnabled = _model.CanPreviewRows;
        ExportButton.IsEnabled = !IsRunning && Results.ShownSet is { IsFinished: true };
        foreach (var tool in new FrameworkElement[]
                 {
                     EditSeparator, AddRowButton, DuplicateRowButton, DeleteRowsButton,
                     SaveChangesButton, DiscardChangesButton, PreviewSqlButton,
                 })
        {
            SetToolIntended(tool, shown == Visibility.Visible);
        }

        UpdateToolbarOverflow();
    }

    private void OnCellEditStarting(object? sender, GridEditStartingEventArgs e)
    {
        if (_model.StartEdit(e.Row, e.Column, out var text) is { } refusal)
        {
            e.Cancel = true;
            ShowRefusal(refusal);
            return;
        }

        // A result's columns pick their editor as a table tab's do (docs/decisions/0018, Type editors).
        var column = e.InPlace ? null : _model.ResultEdits?.Columns.ElementAtOrDefault(e.Column);
        var editor = column is null ? CellEditor.Text : CellEditors.For(column);
        if (column is null || editor == CellEditor.Text)
        {
            e.Text = text;
            return;
        }

        e.Cancel = true;
        var grid = Results.GridView;
        var shown = Results.ShownSet;
        var cell = (grid.FocusedRow, grid.FocusedColumn);
        var (row, at) = (e.Row, e.Column);
        bool IsCurrent() => ReferenceEquals(shown, Results.ShownSet) && cell == (grid.FocusedRow, grid.FocusedColumn);
        CellEditorFlyouts.Open(
            editor,
            new CellEditRequest(grid, column, text, IsCurrent, value => ShowRefusal(_model.CommitEdit(row, at, value))));
    }

    // A refusal keeps the editor open with the reason on it; a focus loss closes the editor, so the status says it too.
    private void OnCellEditCommitting(object? sender, GridEditCommittingEventArgs e)
    {
        if (_model.CommitEdit(e.Row, e.Column, e.Text) is { } refusal)
        {
            var text = RefusalText(refusal) ?? Strings.Get("EditCellReadOnly");
            e.Error = text;
            StatusText.Text = text;
        }
    }

    // The status is a polite live region, so a refusal is read out where the user is.
    private void ShowRefusal(EditRefusal? refusal)
    {
        if (refusal is not null && RefusalText(refusal) is { } text)
        {
            StatusText.Text = text;
        }
    }

    private static string? RefusalText(EditRefusal refusal) => refusal switch
    {
        EditRefusal.TableLocked locked => LockText(locked.Lock),
        EditRefusal.ResultBlocked blocked => BlockText(blocked.Block),
        EditRefusal.CellLocked => Strings.Get("EditCellReadOnly"),
        EditRefusal.SaveBlocked => Strings.Get("ResultEditSaveBlocked"),
        EditRefusal.NotCopyable => Strings.Get("ResultEditNotCopyable"),
        EditRefusal.Invalid invalid => Strings.Error(invalid.Failure),
        _ => null,
    };

    private static string LockText(EditLock locked) => Strings.Get(locked switch
    {
        EditLock.ReadOnlyConnection => "EditLockReadOnly",
        EditLock.NoPrimaryKey => "ResultEditNoPrimaryKey",
        EditLock.KeyUnreadable => "ResultEditKeyUnreadable",
        EditLock.NotOneSelect => "ResultEditNotOneSelect",
        EditLock.MoreThanOneTable => "ResultEditMoreThanOneTable",
        EditLock.Collapsed => "ResultEditCollapsed",
        EditLock.Untraced => "ResultEditUntraced",
        EditLock.KeyNotShown => "ResultEditKeyNotShown",
        _ => "ResultEditColumnsChanged",
    });

    private static string BlockText(ResultEditBlock block) => Strings.Get(block switch
    {
        ResultEditBlock.SeveralResults => "ResultEditSeveralResults",
        ResultEditBlock.OpenTransaction => "ResultEditOpenTransaction",
        ResultEditBlock.UnknownTransaction => "ResultEditUnknownTransaction",
        ResultEditBlock.OtherDatabase => "ResultEditOtherDatabase",
        ResultEditBlock.ColumnsUnread => "ResultEditColumnsUnread",
        ResultEditBlock.Script => "ResultEditScript",
        _ => "ResultEditRunAgain",
    });

    private void OnExport(object sender, RoutedEventArgs e) =>
        ExportRequested?.Invoke(this, EventArgs.Empty);

    private void OnAddRow(object sender, RoutedEventArgs e) => AddRow();

    private void OnDuplicateRow(object sender, RoutedEventArgs e) => DuplicateRows();

    private void OnDeleteRows(object sender, RoutedEventArgs e) => DeleteRows();

    private async void OnSaveChanges(object sender, RoutedEventArgs e) =>
        await _model.SaveRowsAsync().ConfigureAwait(true);

    private async void OnDiscardChanges(object sender, RoutedEventArgs e) =>
        await _model.DiscardRowsAsync().ConfigureAwait(true);

    private async void OnPreviewSql(object sender, RoutedEventArgs e) =>
        await _model.PreviewRowsAsync().ConfigureAwait(true);

    private void OnEditorMenuOpening(object? sender, IList<MenuFlyoutItemBase> items)
    {
        var share = new MenuFlyoutItem
        {
            Text = Strings.Get("ShareQueryCommand"),
            IsEnabled = !string.IsNullOrWhiteSpace(QueryToShare),
        };
        share.Click += (_, _) => ShareRequested?.Invoke(this, ShareKind.Query);
        var save = new MenuFlyoutItem
        {
            Text = Strings.Get("SaveQueryCommand"),
            IsEnabled = CanSaveQuery && !string.IsNullOrWhiteSpace(SqlText.Document.Snapshot()),
        };
        save.Click += (_, _) => SaveQueryRequested?.Invoke(this, EventArgs.Empty);
        items.Add(new MenuFlyoutSeparator());
        items.Add(save);
        items.Add(share);
        var ready = AssistantReady();
        items.Add(new MenuFlyoutSeparator());
        foreach (var action in EditorActions)
        {
            var item = new MenuFlyoutItem { Text = AssistantText.Action(action), IsEnabled = ready };
            item.Click += (_, _) => AskAssistant(action);
            items.Add(item);
        }

        if (_explainVariants.Count > 0)
        {
            var plan = new MenuFlyoutSubItem { Text = Strings.Get("ExplainPlanCommand") };
            foreach (var variant in _explainVariants)
            {
                var item = new MenuFlyoutItem { Text = ExplainLabel(variant) };
                item.Click += (_, _) => ExplainPlan(variant);
                plan.Items.Add(item);
            }

            items.Add(plan);
        }
    }


    // A prefix variant's label is the SQL it sends; a driver plan's is words, which the app says itself.
    private static string ExplainLabel(ExplainVariant variant) =>
        Strings.Get("ExplainVariant_" + variant.Id) is { Length: > 0 } text ? text : variant.Label;

    // The keys come from the shortcut preset, so the tooltips name them from it.
    private void ShowKeys()
    {
        ToolTipService.SetToolTip(RunButton, DisplaySettings.Tip(RunButton.Label, "executeAllStatements"));
        ToolTipService.SetToolTip(StopButton, DisplaySettings.Tip(StopButton.Label, "cancelQuery"));
        ToolTipService.SetToolTip(
            HistoryToolbarButton, DisplaySettings.Tip(HistoryToolbarButton.Label, "toggleHistory"));
        ToolTipService.SetToolTip(
            ConsoleSettingsButton, DisplaySettings.Tip(ConsoleSettingsButton.Label, "showSettings"));
        ToolTipService.SetToolTip(CommitToolbarButton, CommitToolbarButton.Label);
        ToolTipService.SetToolTip(RollbackToolbarButton, RollbackToolbarButton.Label);
        ToolTipService.SetToolTip(FormatQueryButton, DisplaySettings.Tip(FormatQueryButton.Label, "formatQuery"));
        ToolTipService.SetToolTip(ExportButton, DisplaySettings.Tip(ExportButton.Label, "exportResults"));
        ToolTipService.SetToolTip(PlaygroundButton, PlaygroundButton.Label);
        ToolTipService.SetToolTip(ServicesButton, ServicesButton.Label);
        ToolTipService.SetToolTip(AddRowButton, DisplaySettings.Tip(AddRowButton.Label, "addRow"));
        ToolTipService.SetToolTip(DuplicateRowButton, DisplaySettings.Tip(DuplicateRowButton.Label, "duplicateRow"));
        ToolTipService.SetToolTip(DeleteRowsButton, DeleteRowsButton.Label);
        ToolTipService.SetToolTip(SaveChangesButton, DisplaySettings.Tip(SaveChangesButton.Label, "saveChanges"));
        ToolTipService.SetToolTip(
            DiscardChangesButton, DisplaySettings.Tip(DiscardChangesButton.Label, "discardChanges"));
        ToolTipService.SetToolTip(PreviewSqlButton, DisplaySettings.Tip(PreviewSqlButton.Label, "previewSQL"));
    }
    private void OnRun(object sender, RoutedEventArgs e) => Run();

    private async void OnFormatQuery(object sender, RoutedEventArgs e)
    {
        SqlText.Focus(FocusState.Programmatic);
        await SqlText.FormatAsync().ConfigureAwait(true);
    }

    // :w runs the query, as the macOS editor's does.
    private void OnVimCommand(object? sender, string command)
    {
        switch (VimCommandLine.Parse(command, TabCount()))
        {
            case VimExCommand.RunQuery:
                Run();
                break;
            case { } tabCommand:
                TabCommandRequested?.Invoke(this, tabCommand);
                break;
        }
    }

    private void ShowVimStatus()
    {
        if (SqlText.Vim is not { } vim)
        {
            VimBadge.Visibility = Visibility.Collapsed;
            VimKeysText.Visibility = Visibility.Collapsed;
            return;
        }
        // Vim's own mode names, which Vim's translations word; the command line shows what was typed.
        var label = vim.Mode == VimMode.CommandLine ? vim.ModeLabel : Strings.Get("VimMode" + vim.Mode);
        VimModeText.Text = label;
        AutomationProperties.SetName(VimModeText, Strings.Format("VimModeName", label));
        VimBadge.Visibility = Visibility.Visible;
        var state = vim.Mode switch
        {
            VimMode.Insert => "VimInsert",
            VimMode.Replace => "VimReplace",
            VimMode.Visual or VimMode.VisualLine => "VimVisual",
            VimMode.CommandLine => "VimCommand",
            _ => "VimNormal",
        };
        VisualStateManager.GoToState(this, state, false);
        var keys = vim.RecordingRegister is not { } register ? vim.PendingKeys
            : vim.PendingKeys.Length == 0 ? Strings.Format("VimRecording", register)
            : Strings.Format("VimKeysRecording", vim.PendingKeys, register);
        VimKeysText.Text = keys;
        VimKeysText.Visibility = keys.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnRolledBackBarClosed(InfoBar sender, InfoBarClosedEventArgs args) =>
        RolledBackBar.Visibility = Visibility.Collapsed;

    private void OnStop(object sender, RoutedEventArgs e) => Stop();

    private enum EditTarget
    {
        Editor,
        Grid,
        Messages,
    }

    // The history opens on first use, so a tab made before it opened still keeps its runs.
    private sealed class SharedHistoryRecorder(Workbench workbench, DatabaseSession session, Action recorded)
        : IHistoryRecorder
    {
        public async Task RecordAsync(HistoryRun run)
        {
            if (await workbench.GetHistoryAsync().ConfigureAwait(true) is { } history)
            {
                await new CoreHistoryRecorder(history, session, recorded).RecordAsync(run).ConfigureAwait(true);
            }
        }
    }
}
