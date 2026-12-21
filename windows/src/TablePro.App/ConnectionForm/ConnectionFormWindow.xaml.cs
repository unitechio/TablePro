using System.Globalization;
using System.Runtime.InteropServices;
using Microsoft.UI.Composition.SystemBackdrops;
using Microsoft.UI.Windowing;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Microsoft.Windows.Storage.Pickers;
using TablePro.App.Model;
using TablePro.App.Services;
using TablePro.Interop;
using Windows.ApplicationModel.DataTransfer;
using Windows.Graphics;
using Windows.System;

namespace TablePro.App.ConnectionForm;

internal sealed record FormResult(SavedConnection Saved, bool Connect, bool ChangesConnect);

// An edit of a team's copy went to the team: what the publish said.
internal sealed record TeamEditResult(TeamConnectionRow Row, TeamPublishOutcome Outcome);

// A separate window lets the form stay open while the workspace remains usable.
public sealed partial class ConnectionFormWindow : Window
{
    private static readonly string[] Colors = ["", "blue", "teal", "green", "yellow", "orange", "red", "pink", "purple", "slate"];

    private readonly Workbench _workbench;
    // Native AOT trims OverlappedPresenter's wrapper, so AppWindow.Presenter reads back as its base type.
    private readonly OverlappedPresenter _presenter = OverlappedPresenter.Create();
    private bool _isNew;
    private SavedConnection? _existing;
    private bool _fillingEngine;
    private ConnectionDraft? _draft;
    private DatabaseEngine? _engine;
    private bool _createFile;
    private IReadOnlyList<ConnectionGroup> _groups = [];
    private int _groupsRead;
    private bool _groupsShown;
    private readonly Guid? _groupToSelect;
    private CancellationTokenSource? _testing;
    private bool _busy;
    private bool _fillingTls;
    private bool _fillingOracle;
    private IReadOnlyDictionary<string, string> _tnsAliases = new Dictionary<string, string>();
    private TlsRemedy? _remedy;
    // A team's copy, which a save publishes to the team instead of the library, under the sign-in shown when it opened.
    private readonly TeamConnectionRow? _teamCopy;
    private readonly TeamDestination? _teamDestination;
    // The team's secrets the form opened with, null when they could not be read; a secret changes only when its field
    // no longer holds what it showed.
    private readonly ConnectionSecrets? _teamShown;

    internal ConnectionFormWindow(
        Workbench workbench, Window owner, SavedConnection? existing, ConnectionDraft? draft = null)
    {
        _workbench = workbench;
        _isNew = existing is null;
        _existing = existing;
        Key = Keys(existing?.Id);
        InitializeComponent();
        EngineGrid.ContainerContentChanging += OnEngineContainerChanging;
        ExtendsContentIntoTitleBar = true;
        SetTitleBar(FormTitleBar);
        Title = Strings.Get(_isNew ? "NewConnectionTitle" : "EditConnectionTitle");
        FormTitleBar.Title = Title;
        AppWindow.SetIcon(Path.Combine(AppContext.BaseDirectory, "Assets", "AppIcon.ico"));
        if (MicaController.IsSupported())
        {
            SystemBackdrop = new MicaBackdrop();
        }

        WindowInterop.SetOwner(this, owner);
        Place(owner);
        Themes.Apply(this, workbench.Settings.Theme);
        FillEngines(string.Empty);
        FillColors();
        FillEngineDrivers();
        ClearFieldHeaders();
        Closed += (_, _) =>
        {
            _testing?.Cancel();
            workbench.ScopeChanged -= OnScopeChanged;
        };
        // A new connection lands in the active project, so its groups follow a switch made in another window.
        if (existing is null)
        {
            workbench.ScopeChanged += OnScopeChanged;
        }

        _groupToSelect = existing?.GroupId;
        if (existing is not null && workbench.Engine(existing.EngineId) is { } engine)
        {
            ShowDetails(engine, ConnectionDraft.From(existing, engine));
        }
        else if (draft is not null && workbench.Engine(draft.EngineId) is { } drafted)
        {
            ShowDetails(drafted, draft);
        }
        else
        {
            ShowChooser();
        }

        _ = LoadGroupsAsync();
    }

    // An owner's, admin's or editor's edit of a team's copy (core ADR 0080), as the macOS app opens it: the copy's
    // settings with the passwords the team uses, and the edit names only a password whose field changed.
    internal ConnectionFormWindow(Workbench workbench, Window owner, TeamConnectionRow teamCopy, ConnectionSecrets? shown)
        : this(workbench, owner, teamCopy.Connection)
    {
        _teamCopy = teamCopy;
        _teamShown = shown;
        if (workbench.Engine(teamCopy.Connection.EngineId) is { } engine)
        {
            var draft = ConnectionDraft.From(teamCopy.Connection, engine);
            draft.Password = shown?.DatabasePassword ?? string.Empty;
            draft.SshPassword = shown?.SshPassword ?? string.Empty;
            ShowDetails(engine, draft);
        }

        _teamDestination = workbench.TeamLibrary.Destination(teamCopy.Team);
        Key = TeamKeys(teamCopy);
        Title = Strings.Get("EditTeamConnectionTitle");
        FormTitleBar.Title = Title;
        // The team's copy keeps no group of this computer, and a test would sign in with this computer's credentials.
        GroupCard.Visibility = Visibility.Collapsed;
        TestButton.Visibility = Visibility.Collapsed;
        // A team's copy publishes on OK; Apply would publish twice under a stale row.
        ApplyButton.IsEnabled = false;
    }

    internal event EventHandler<FormResult>? Completed;

    internal event EventHandler<TeamEditResult>? TeamEditCompleted;

    // A URL pasted on the Connections page while this new connection's form is open replaces what it holds.
    internal void ShowDraft(ConnectionDraft draft)
    {
        if (_isNew && !_busy && _workbench.Engine(draft.EngineId) is { } engine)
        {
            ShowDetails(engine, draft);
        }
    }

    internal string Key { get; }

    internal static string Keys(Guid? id) => id?.ToString() ?? "new";

    internal static string TeamKeys(TeamConnectionRow row) => "team/" + row.Team + "/" + row.Id.ToLowerInvariant();

    private void Place(Window owner)
    {
        var scale = WindowInterop.Scale(owner);
        var size = new SizeInt32((int)(860 * scale), (int)(760 * scale));
        var center = owner.AppWindow.Position;
        var ownerSize = owner.AppWindow.Size;
        AppWindow.MoveAndResize(new RectInt32(
            center.X + Math.Max(0, (ownerSize.Width - size.Width) / 2),
            center.Y + Math.Max(0, (ownerSize.Height - size.Height) / 2),
            size.Width,
            size.Height));
        _presenter.IsMinimizable = false;
        _presenter.PreferredMinimumWidth = (int)(680 * scale);
        _presenter.PreferredMinimumHeight = (int)(540 * scale);
        AppWindow.SetPresenter(_presenter);
    }

    // By family, as the macOS app lists them.
    private void FillEngines(string query)
    {
        EngineSource.Source = EngineCatalog.Sections(_workbench.Engines, query)
            .Select(section => new EngineGroup(
                Strings.Get("EngineGroup_" + section.Category),
                section.Engines.Select(Choice).ToList()))
            .ToList();
    }

    private static EngineChoice Choice(DatabaseEngine engine) => new(
        engine,
        engine.DefaultPort is { } port
            ? Strings.Format("EngineDefaultPort", port)
            : Strings.List(engine.FileSuffixes.Select(suffix => "." + suffix)));

    private void FillColors()
    {
        ColorBox.Items.Clear();
        foreach (var color in Colors)
        {
            ColorBox.Items.Add(new ComboBoxItem
            {
                Content = Strings.Get(color.Length == 0 ? "ColorNone" : "Color_" + color),
                Tag = color,
            });
        }
    }

    private async void OnScopeChanged(object? sender, EventArgs e) => await LoadGroupsAsync().ConfigureAwait(true);

    private async Task LoadGroupsAsync()
    {
        var read = ++_groupsRead;
        IReadOnlyList<ConnectionGroup> groups;
        try
        {
            var scope = LibraryScope.FormScope(_existing, _workbench.ActiveProject);
            var snapshot = await _workbench.Library.GetSnapshotAsync(scope).ConfigureAwait(true);
            groups = snapshot.Groups;
        }
        catch (TableProException)
        {
            groups = [];
        }

        // A later read is of the scope as it is now; this one would list another project's groups.
        if (read != _groupsRead)
        {
            return;
        }

        // The group picked stays picked while the new scope still holds it.
        var picked = _groupsShown && GroupBox.SelectedItem is ComboBoxItem chosen ? chosen.Tag as Guid? : null;
        _groups = groups;
        var byId = _groups.ToDictionary(group => group.Id);
        GroupBox.Items.Clear();
        GroupBox.Items.Add(new ComboBoxItem { Content = Strings.Get("GroupNone"), Tag = null });
        foreach (var group in _groups)
        {
            GroupBox.Items.Add(new ComboBoxItem { Content = LibraryTree.GroupPath(group.Id, byId), Tag = group.Id });
        }

        var selected = _groupsShown ? picked : _draft?.GroupId ?? _groupToSelect;
        _groupsShown = true;
        GroupBox.SelectedItem = GroupBox.Items.OfType<ComboBoxItem>().FirstOrDefault(item => item.Tag is Guid id && id == selected)
            ?? GroupBox.Items[0];
    }

    private void ShowChooser()
    {
        ChooserPage.Visibility = Visibility.Visible;
        DetailsPage.Visibility = Visibility.Collapsed;
        Footer.Visibility = Visibility.Collapsed;
        FormTitleBar.IsBackButtonVisible = false;
        EngineSearch.Focus(FocusState.Programmatic);
    }

    private void ShowDetails(DatabaseEngine engine, ConnectionDraft draft)
    {
        _engine = engine;
        _draft = draft;
        _createFile = false;
        ChooserPage.Visibility = Visibility.Collapsed;
        DetailsPage.Visibility = Visibility.Visible;
        Footer.Visibility = Visibility.Visible;
        FormTitleBar.IsBackButtonVisible = _isNew;
        EngineIcon.Content = EngineIcons.Glyph(engine.Id);
        _fillingEngine = true;
        EngineDriverBox.SelectedItem = EngineDriverBox.Items.OfType<ComboBoxItem>()
            .FirstOrDefault(item => item.Tag as string == engine.Id);
        EngineDriverBox.IsEnabled = _isNew;
        _fillingEngine = false;
        FormTabs.SelectedItem = FormTabGeneral;
        ShowTab(0);

        NetworkFields.Visibility = draft.IsFileEngine ? Visibility.Collapsed : Visibility.Visible;
        FileFields.Visibility = draft.IsFileEngine ? Visibility.Visible : Visibility.Collapsed;
        SshExpander.Visibility = draft.IsFileEngine ? Visibility.Collapsed : Visibility.Visible;
        TlsExpander.Visibility = draft.IsFileEngine ? Visibility.Collapsed : Visibility.Visible;
        SshSslFileNote.Visibility = draft.IsFileEngine ? Visibility.Visible : Visibility.Collapsed;

        NameBox.Text = draft.Name;
        HostBox.Text = draft.Host;
        PortBox.Text = draft.Port;
        UserBox.Text = draft.UserName;
        PasswordInput.Password = draft.Password;
        SetPasswordRevealed(PasswordInput, PasswordRevealIcon, revealed: false);
        SetPasswordRevealed(SshPasswordInput, SshPasswordRevealIcon, revealed: false);
        PasswordInput.PlaceholderText = draft.IsNew ? string.Empty : Strings.Get("PasswordKeptPlaceholder");
        DatabaseBox.Text = draft.Database;
        DatabaseBox.PlaceholderText = Strings.Get(
            engine.Id == "oracle" ? "OracleDatabasePlaceholder" : "DatabaseBox.PlaceholderText");
        // Oracle roles ride on the username: "sys as sysdba".
        UserBox.PlaceholderText = engine.Id == "oracle" ? Strings.Get("OracleUserPlaceholder") : string.Empty;
        var oracle = draft.IsOracle ? Visibility.Visible : Visibility.Collapsed;
        OracleOptionsPanel.Visibility = oracle;
        OracleAdvancedPanel.Visibility = oracle;
        ConnectionTypeLabel.Visibility = oracle;
        OracleTypeBox.Visibility = oracle;
        OracleDriverLabel.Visibility = oracle;
        OracleDriverBox.Visibility = oracle;
        UrlLabel.Visibility = oracle;
        UrlPanel.Visibility = oracle;
        Grid.SetColumnSpan(TargetGrid, draft.IsOracle ? 1 : 3);
        if (draft.IsOracle)
        {
            FillOracle(draft);
        }
        else
        {
            HostLabel.Visibility = Visibility.Visible;
            HostBox.Visibility = Visibility.Visible;
            PortLabel.Visibility = Visibility.Visible;
            PortBox.Visibility = Visibility.Visible;
            DatabaseBox.Visibility = Visibility.Visible;
            OracleSidBox.Visibility = Visibility.Collapsed;
            OracleTnsGrid.Visibility = Visibility.Collapsed;
            TnsChoiceLabel.Visibility = Visibility.Collapsed;
            OracleTnsChoiceBox.Visibility = Visibility.Collapsed;
            DescriptorLabel.Visibility = Visibility.Collapsed;
            OracleDescriptorBox.Visibility = Visibility.Collapsed;
            TargetLabel.Text = Strings.Get("FormTargetDatabase");
        }
        FileBox.Text = draft.IsFileEngine ? draft.Database : string.Empty;
        SshSwitch.IsOn = draft.UseSsh;
        SshHostBox.Text = draft.SshHost;
        SshPortBox.Text = draft.SshPort;
        SshUserBox.Text = draft.SshUserName;
        SshAuthBox.SelectedIndex = (int)draft.SshAuth;
        SshKeyBox.Text = draft.SshKeyPath;
        SshPasswordInput.Password = string.Empty;
        SshJumpHostsBox.Text = draft.JumpHosts;
        AuthBox.IsEnabled = engine.SupportsIntegratedAuth;
        AuthBox.SelectedIndex = draft.IntegratedAuth && engine.SupportsIntegratedAuth ? 1 : 0;
        PasswordSaveBox.SelectedIndex = (int)draft.PasswordSave;
        FillTlsModes(engine, draft.TlsMode);
        CaFileBox.Text = draft.CaFile;
        ServerNameBox.Text = draft.ServerName;
        ClientCertificateBox.Text = draft.ClientCertificate;
        ClientKeyBox.Text = draft.ClientKey;
        SafeModeBox.SelectedIndex = (int)draft.SafeMode;
        AiPolicyBox.SelectedIndex = (int)draft.AiPolicy;
        ExternalAccessBox.SelectedIndex = (int)draft.ExternalAccess;
        TimeoutBox.Text = draft.Timeout;
        ConnectTimeoutBox.Text = draft.ConnectTimeout;
        LocalOnlyCard.Visibility = ConnectionDraft.OffersLocalOnly(_workbench.Settings.Sync.Provider, _teamCopy is not null)
            ? Visibility.Visible
            : Visibility.Collapsed;
        LocalOnlySwitch.IsOn = draft.LocalOnly;
        ColorBox.SelectedIndex = Math.Max(0, Array.IndexOf(Colors, draft.Color ?? string.Empty));
        NameBox.PlaceholderText = draft.SuggestedName();
        ClearErrors();
        SetStatus(string.Empty, null);
        UpdateSsh();
        UpdateAuthentication();
        UpdateTls();
        UpdateSummaries();
        UpdateTabNotes();
        (draft.IsFileEngine ? (Control)FileBox : HostBox).Focus(FocusState.Programmatic);
    }

    private ConnectionDraft ReadDraft()
    {
        var draft = _draft!;
        draft.Name = NameBox.Text;
        if (draft.IsFileEngine)
        {
            draft.Database = FileBox.Text;
        }
        else
        {
            draft.Host = HostBox.Text;
            draft.Port = PortBox.Text;
            draft.UserName = UserBox.Text;
            draft.IntegratedAuth = AuthBox.SelectedIndex == 1;
            draft.Password = PasswordInput.Password;
            draft.PasswordSave = PasswordSaveBox.SelectedIndex == 1
                ? PasswordSavePolicy.Never
                : PasswordSavePolicy.Forever;
            draft.Database = DatabaseBox.Text;
            draft.UseSsh = SshSwitch.IsOn;
            draft.SshHost = SshHostBox.Text;
            draft.SshPort = SshPortBox.Text;
            draft.SshUserName = SshUserBox.Text;
            draft.SshAuth = (SshAuthMethod)Math.Max(0, SshAuthBox.SelectedIndex);
            draft.SshKeyPath = SshKeyBox.Text;
            draft.SshPassword = SshPasswordInput.Password;
            draft.JumpHosts = SshJumpHostsBox.Text;
            draft.TlsMode = SelectedTlsMode;
            draft.CaFile = CaFileBox.Text;
            draft.ServerName = ServerNameBox.Text;
            draft.ClientCertificate = ClientCertificateBox.Text;
            draft.ClientKey = ClientKeyBox.Text;
            if (draft.IsOracle)
            {
                draft.OracleType = SelectedOracleType;
                draft.OracleSid = OracleSidBox.Text;
                draft.OracleTnsAlias = OracleTnsAliasBox.Text;
                draft.OracleDescriptor = OracleDescriptorBox.Text;
                draft.OracleUrl = OracleUrlBox.Text;
                draft.OracleDriver = SelectedOracleDriver;
                draft.OracleInstantClientDir = OracleInstantClientBox.Text;
                draft.OracleReadOnly = OracleReadOnlySwitch.IsOn;
                draft.OracleTransactionControl = OracleTransactionBox.SelectedIndex == 1
                    ? OracleTransactionControl.Manual
                    : OracleTransactionControl.Auto;
                draft.OracleKeepAlive = OracleKeepAliveBox.Text;
                draft.OracleAutoDisconnect = OracleAutoDisconnectBox.Text;
                draft.OracleTimeZone = OracleTimeZoneBox.Text;
                draft.OracleStartupScript = OracleStartupScriptBox.Text;
            }
        }

        draft.SafeMode = (SafeMode)Math.Max(0, SafeModeBox.SelectedIndex);
        draft.AiPolicy = (AiPolicy)Math.Max(0, AiPolicyBox.SelectedIndex);
        draft.ExternalAccess = ExternalAccessBox.SelectedIndex < 0
            ? ExternalAccess.ReadOnly
            : (ExternalAccess)ExternalAccessBox.SelectedIndex;
        draft.Timeout = TimeoutBox.Text;
        draft.ConnectTimeout = ConnectTimeoutBox.Text;
        draft.LocalOnly = LocalOnlySwitch.IsOn;
        draft.Color = ColorBox.SelectedItem is ComboBoxItem { Tag: string color } && color.Length > 0 ? color : null;
        draft.GroupId = GroupBox.SelectedItem is ComboBoxItem { Tag: Guid group } ? group : null;
        return draft;
    }

    private bool Validate()
    {
        ClearErrors();
        var draft = ReadDraft();
        var errors = draft.Validate().ToList();
        if (draft is { IsFileEngine: false, UseSsh: true } && !string.IsNullOrWhiteSpace(draft.JumpHosts))
        {
            try
            {
                TableProCore.CheckJumpHosts(draft.JumpHosts);
            }
            catch (TableProException)
            {
                errors.Add(new FieldError(FormField.JumpHosts, FieldProblem.Invalid));
            }
        }

        if (errors.Count == 0)
        {
            return true;
        }

        Control? first = null;
        foreach (var error in errors)
        {
            var field = Field(error.Field);
            SetError(field, Message(error));
            first ??= field;
            if (error.Field is FormField.SshHost or FormField.SshPort or FormField.SshKey or FormField.JumpHosts)
            {
                ShowTab(2);
                SshExpander.IsExpanded = true;
            }
            else if (error.Field is FormField.ClientKey)
            {
                ShowTab(2);
                TlsExpander.IsExpanded = true;
            }
            else if (error.Field is FormField.Timeout or FormField.ConnectTimeout
                or FormField.OracleKeepAlive or FormField.OracleAutoDisconnect)
            {
                ShowTab(1);
                OptionsExpander.IsExpanded = true;
            }
            else
            {
                ShowTab(0);
            }
        }

        SetStatus(Strings.Get("FormHasErrors"), false);
        first?.Focus(FocusState.Programmatic);
        return false;
    }

    private TextBox Field(FormField field) => field switch
    {
        FormField.Host => HostBox,
        FormField.Port => PortBox,
        FormField.File => FileBox,
        FormField.SshHost => SshHostBox,
        FormField.SshPort => SshPortBox,
        FormField.SshKey => SshKeyBox,
        FormField.JumpHosts => SshJumpHostsBox,
        FormField.ClientKey => ClientKeyBox,
        FormField.ConnectTimeout => ConnectTimeoutBox,
        FormField.OracleServiceName => DatabaseBox,
        FormField.OracleSid => OracleSidBox,
        FormField.OracleTnsAlias => OracleTnsAliasBox,
        FormField.OracleDescriptor => OracleDescriptorBox,
        FormField.OracleUrl => OracleUrlBox,
        FormField.OracleKeepAlive => OracleKeepAliveBox,
        FormField.OracleAutoDisconnect => OracleAutoDisconnectBox,
        _ => TimeoutBox,
    };

    private static string Message(FieldError error) => (error.Field, error.Problem) switch
    {
        (FormField.ClientKey, _) => Strings.Get("FieldClientPair"),
        (FormField.JumpHosts, _) => Strings.Get("FieldJumpHosts"),
        (_, FieldProblem.Required) => Strings.Get("FieldRequired"),
        (_, FieldProblem.NotANumber) => Strings.Get("FieldNotANumber"),
        (_, FieldProblem.NotAbsolute) => Strings.Get("FieldNotAbsolute"),
        (FormField.OracleDescriptor, _) => Strings.Get("OracleDescriptorInvalid"),
        (FormField.OracleUrl, _) => Strings.Get("OracleUrlInvalid"),
        (FormField.OracleKeepAlive, _) => Strings.Get("OracleSecondsRange"),
        (FormField.OracleAutoDisconnect, _) => Strings.Get("OracleSecondsRange"),
        (FormField.Timeout, FieldProblem.OutOfRange) => Strings.Get("FieldTimeoutRange"),
        (FormField.ConnectTimeout, FieldProblem.OutOfRange) => Strings.Get("FieldConnectTimeoutRange"),
        _ => Strings.Get("FieldPortRange"),
    };

    // The reason sits under the field, where the guidance for input errors puts it.
    private void SetError(Control field, string message)
    {
        var text = new TextBlock
        {
            Text = message,
            TextWrapping = TextWrapping.Wrap,
            Style = (Style)Root.Resources["FormErrorTextStyle"],
        };
        switch (field)
        {
            case TextBox box:
                box.Description = text;
                break;
            case PasswordBox box:
                box.Description = text;
                break;
            default:
                break;
        }

        Microsoft.UI.Xaml.Automation.AutomationProperties.SetFullDescription(field, message);
    }

    private void ClearErrors()
    {
        TextBox[] boxes =
            [
                HostBox, PortBox, FileBox, SshHostBox, SshPortBox, SshKeyBox, SshJumpHostsBox, ClientKeyBox,
                TimeoutBox, ConnectTimeoutBox, DatabaseBox, OracleSidBox, OracleTnsAliasBox, OracleDescriptorBox,
                OracleUrlBox, OracleKeepAliveBox, OracleAutoDisconnectBox,
            ];
        foreach (var box in boxes)
        {
            box.Description = null;
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetFullDescription(box, string.Empty);
        }
    }

    // A driver message can quote back what it was given; the passwords
    // typed here never reach the status line or its tooltip.
    private string Redacted(string text)
    {
        foreach (var secret in new[] { PasswordInput.Password, SshPasswordInput.Password })
        {
            if (!string.IsNullOrEmpty(secret))
            {
                text = text.Replace(secret, "••••••", StringComparison.Ordinal);
            }
        }

        return text;
    }

    private void SetStatus(string text, bool? success)
    {
        text = Redacted(text);
        OracleDiagnosticText.Visibility = Visibility.Collapsed;
        _remedy = null;
        TlsRemedyButton.Visibility = Visibility.Collapsed;
        StatusText.Text = text;
        StatusText.Style = (Style)Root.Resources[success switch
        {
            true => "FormSuccessTextStyle",
            false => "FormErrorTextStyle",
            null => "FormNeutralTextStyle",
        }];
        ToolTipService.SetToolTip(StatusText, string.IsNullOrEmpty(text) ? null : text);
        CopyStatusButton.Content = Strings.Get("CopyStatus");
        CopyStatusButton.Visibility = string.IsNullOrEmpty(text) ? Visibility.Collapsed : Visibility.Visible;
        // A failure can be searched by its code, and an Oracle code has the vendor's own page.
        SearchErrorButton.Visibility = success == false && text.Length > 0
            ? Visibility.Visible
            : Visibility.Collapsed;
        TroubleshootingButton.Visibility = success == false && ErrorHelp.TroubleshootingUri(text) is not null
            ? Visibility.Visible
            : Visibility.Collapsed;
    }

    private async void OnSearchError(object sender, RoutedEventArgs e) =>
        await Launcher.LaunchUriAsync(ErrorHelp.SearchUri(StatusText.Text));

    private async void OnTroubleshooting(object sender, RoutedEventArgs e)
    {
        if (ErrorHelp.TroubleshootingUri(StatusText.Text) is { } page)
        {
            await Launcher.LaunchUriAsync(page);
        }
    }

    // The whole test result, diagnostic included, for pasting into a
    // report; the status line is already redacted, and this redacts
    // again so nothing typed here can ride along.
    private async void OnCopyStatus(object sender, RoutedEventArgs e)
    {
        var parts = new[] { StatusText.Text, OracleDiagnosticText.Text }
            .Where(part => !string.IsNullOrEmpty(part));
        var package = new DataPackage();
        package.SetText(Redacted(string.Join(Environment.NewLine, parts)));
        try
        {
            Clipboard.SetContent(package);
            Clipboard.Flush();
        }
        catch (COMException)
        {
            return;
        }

        CopyStatusButton.Content = Strings.Get("StatusCopied");
        await Task.Delay(TimeSpan.FromSeconds(2)).ConfigureAwait(true);
        if (CopyStatusButton.Content as string == Strings.Get("StatusCopied"))
        {
            CopyStatusButton.Content = Strings.Get("CopyStatus");
        }
    }

    private void SetFailure(CoreError error)
    {
        var message = error.TlsFailure is { } failure
            ? Strings.Get("TlsFailure_" + failure)
            : string.Empty;
        if (!string.IsNullOrEmpty(message) && !string.IsNullOrEmpty(error.Server?.Message))
        {
            message = Strings.Format("ErrorWithServerMessage", message, error.Server.Message);
        }

        SetStatus(string.IsNullOrEmpty(message) ? Strings.Error(error) : message, false);
        _remedy = error.TlsFailure is { } tlsFailure
            ? TlsRemedies.For(tlsFailure, _engine?.ShowsServerName(SshSwitch.IsOn) == true)
            : null;
        if (_remedy is { } remedy)
        {
            TlsRemedyButton.Content = Strings.Get("TlsRemedy_" + remedy);
            TlsRemedyButton.Visibility = Visibility.Visible;
        }
    }

    private void OnTlsRemedy(object sender, RoutedEventArgs e)
    {
        ShowTab(2);
        TlsExpander.IsExpanded = true;
        Control target = _remedy switch
        {
            TlsRemedy.ChooseCaCertificate => CaFileBox,
            TlsRemedy.SetServerName => ServerNameBox,
            _ => TlsModeBox,
        };
        target.StartBringIntoView();
        target.Focus(FocusState.Programmatic);
        TlsModeBox.IsDropDownOpen = _remedy is TlsRemedy.ChangeEncryption;
    }

    private void SetBusy(bool busy)
    {
        _busy = busy;
        TestButton.IsEnabled = !busy;
        OkButton.IsEnabled = !busy;
        ApplyButton.IsEnabled = !busy && _teamCopy is null;
        TestRing.IsActive = busy;
    }

    private TlsMode SelectedTlsMode => TlsModeBox.SelectedItem is ComboBoxItem { Tag: TlsMode mode }
        ? mode
        : TlsMode.Disable;

    private void FillTlsModes(DatabaseEngine engine, TlsMode selected)
    {
        _fillingTls = true;
        TlsModeBox.Items.Clear();
        // A stored mode the engine does not offer shows as the one it rounds up to, never the weakest in the list.
        if (!engine.SupportedTlsModes.Contains(selected))
        {
            selected = TlsModes.AtLeastIn(selected, engine.SupportedTlsModes);
        }

        foreach (var mode in engine.SupportedTlsModes)
        {
            var item = new ComboBoxItem { Content = Strings.Get("TlsMode_" + mode), Tag = mode };
            TlsModeBox.Items.Add(item);
            if (mode == selected)
            {
                TlsModeBox.SelectedItem = item;
            }
        }

        if (TlsModeBox.SelectedItem is null && TlsModeBox.Items.Count > 0)
        {
            TlsModeBox.SelectedIndex = 0;
        }

        _fillingTls = false;
    }

    private void OnPortChanged(object sender, TextChangedEventArgs e)
    {
        if (_draft is null || _engine is null || _fillingTls)
        {
            return;
        }

        _draft.Port = PortBox.Text;
        RefreshOracleUrl();
        _draft.FollowTlsDefault(_engine);
        if (SelectedTlsMode != _draft.TlsMode)
        {
            FillTlsModes(_engine, _draft.TlsMode);
            UpdateTls();
            UpdateSummaries();
        }
    }

    private void UpdateAuthentication()
    {
        var visibility = AuthBox.SelectedIndex == 1 ? Visibility.Collapsed : Visibility.Visible;
        UserLabel.Visibility = visibility;
        UserBox.Visibility = visibility;
        PasswordLabel.Visibility = visibility;
        PasswordGrid.Visibility = visibility;
        PasswordSaveLabel.Visibility = visibility;
        PasswordSaveBox.Visibility = visibility;
    }

    private void UpdateTls()
    {
        var verifies = SelectedTlsMode is TlsMode.VerifyCa or TlsMode.VerifyFull or TlsMode.Strict;
        CaFileCard.Visibility = verifies ? Visibility.Visible : Visibility.Collapsed;
        var serverName = verifies && _engine?.ShowsServerName(SshSwitch.IsOn) == true;
        ServerNameCard.Visibility = serverName ? Visibility.Visible : Visibility.Collapsed;
        var clientIdentity = _engine?.SupportsClientIdentity == true && SelectedTlsMode != TlsMode.Disable;
        ClientCertificateCard.Visibility = clientIdentity ? Visibility.Visible : Visibility.Collapsed;
        ClientKeyCard.Visibility = clientIdentity ? Visibility.Visible : Visibility.Collapsed;
    }

    private void OnAuthChanged(object sender, SelectionChangedEventArgs e) => UpdateAuthentication();

    // The eye shows the password until it is pressed again; nothing about it is saved.
    private void OnPasswordReveal(object sender, RoutedEventArgs e) =>
        SetPasswordRevealed(
            PasswordInput, PasswordRevealIcon, PasswordInput.PasswordRevealMode == PasswordRevealMode.Hidden);

    private void OnSshPasswordReveal(object sender, RoutedEventArgs e) =>
        SetPasswordRevealed(
            SshPasswordInput,
            SshPasswordRevealIcon,
            SshPasswordInput.PasswordRevealMode == PasswordRevealMode.Hidden);

    private static void SetPasswordRevealed(PasswordBox box, FontIcon icon, bool revealed)
    {
        box.PasswordRevealMode = revealed ? PasswordRevealMode.Visible : PasswordRevealMode.Hidden;
        icon.Glyph = revealed ? "\uE1ED" : "\uE890";
    }

    private void OnTlsChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_draft is not null)
        {
            // A fill selects the draft's own mode, so only a different one is the user's pick.
            if (!_fillingTls && SelectedTlsMode != _draft.TlsMode)
            {
                _draft.TlsMode = SelectedTlsMode;
                _draft.TlsModeChosen = true;
            }

            UpdateTls();
            UpdateSummaries();
        }
    }

    private void UpdateSsh()
    {
        var method = (SshAuthMethod)Math.Max(0, SshAuthBox.SelectedIndex);
        SshKeyCard.Visibility = method == SshAuthMethod.PrivateKey ? Visibility.Visible : Visibility.Collapsed;
        SshPasswordCard.Visibility = method == SshAuthMethod.Password ? Visibility.Visible : Visibility.Collapsed;
    }

    // Each section says what it holds while folded.
    private void UpdateSummaries()
    {
        var server = string.IsNullOrWhiteSpace(SshUserBox.Text)
            ? SshHostBox.Text.Trim()
            : $"{SshUserBox.Text.Trim()}@{SshHostBox.Text.Trim()}";
        var jumps = SshJumpHostsBox.Text.Trim();
        SshExpander.Description = SshSwitch.IsOn && !string.IsNullOrWhiteSpace(SshHostBox.Text)
            ? jumps.Length == 0 ? server : Strings.Format("SshThroughSummary", server, jumps)
            : Strings.Get(SshSwitch.IsOn ? "SshOnSummary" : "SshOffSummary");
        TlsExpander.Description = (TlsModeBox.SelectedItem as ComboBoxItem)?.Content as string ?? string.Empty;
        var safeMode = (SafeModeBox.SelectedItem as ComboBoxItem)?.Content as string ?? string.Empty;
        List<string> options = [Strings.Format("OptionsSummary", safeMode)];
        if (!string.IsNullOrWhiteSpace(ConnectTimeoutBox.Text))
        {
            options.Add(Strings.Format("OptionsSummaryConnectTimeout", ConnectTimeoutBox.Text.Trim()));
        }

        if (!string.IsNullOrWhiteSpace(TimeoutBox.Text))
        {
            options.Add(Strings.Format("OptionsSummaryTimeout", TimeoutBox.Text.Trim()));
        }

        OptionsExpander.Description = Strings.List(options);
        var color = (ColorBox.SelectedItem as ComboBoxItem)?.Content as string ?? string.Empty;
        var group = (GroupBox.SelectedItem as ComboBoxItem)?.Content as string ?? string.Empty;
        AppearanceExpander.Description = Strings.Format("AppearanceSummary", color, group);
    }

    // The card says what the chosen policy sends, as the Linux connection dialog does.
    private void OnAiPolicyChanged(object sender, SelectionChangedEventArgs e) =>
        AiPolicyCard.Description = Strings.Get(AiPolicyBox.SelectedIndex switch
        {
            1 => "AiPolicyAllowDescription",
            2 => "AiPolicyNeverDescription",
            _ => "AiPolicyAskDescription",
        });

    private void OnExternalAccessChanged(object sender, SelectionChangedEventArgs e) =>
        ExternalAccessCard.Description = Strings.Get(ExternalAccessBox.SelectedIndex switch
        {
            0 => "ExternalAccessBlockedDescription",
            2 => "ExternalAccessReadWriteDescription",
            _ => "ExternalAccessReadOnlyDescription",
        });

    private void OnSummaryChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_draft is not null)
        {
            UpdateSummaries();
        }
    }

    private void OnSshToggled(object sender, RoutedEventArgs e)
    {
        UpdateTls();
        UpdateSummaries();
        if (SshSwitch.IsOn)
        {
            SshExpander.IsExpanded = true;
        }
    }

    private void OnSshAuthChanged(object sender, SelectionChangedEventArgs e) => UpdateSsh();

    private void OnTimeoutChanged(object sender, TextChangedEventArgs e)
    {
        if (_draft is not null)
        {
            UpdateSummaries();
        }
    }

    private void OnSshSummaryChanged(object sender, TextChangedEventArgs e)
    {
        if (_draft is not null)
        {
            UpdateSummaries();
        }
    }


    private OracleConnectionType SelectedOracleType =>
        OracleTypeBox.SelectedItem is ComboBoxItem { Tag: string tag }
        && Enum.TryParse<OracleConnectionType>(tag, out var type)
            ? type
            : OracleConnectionType.Service;

    private OracleDriver SelectedOracleDriver =>
        OracleDriverBox.SelectedItem is ComboBoxItem { Tag: string tag }
        && Enum.TryParse<OracleDriver>(tag, out var driver)
            ? driver
            : OracleDriver.Thin;

    private void FillOracle(ConnectionDraft draft)
    {
        _fillingOracle = true;
        OracleTypeBox.SelectedIndex = draft.OracleType switch
        {
            OracleConnectionType.Sid => 0,
            OracleConnectionType.Tns => 2,
            OracleConnectionType.LongForm => 3,
            OracleConnectionType.Url => 4,
            _ => 1,
        };
        OracleSidBox.Text = draft.OracleSid;
        OracleTnsAliasBox.Text = draft.OracleTnsAlias;
        OracleDescriptorBox.Text = draft.OracleDescriptor;
        OracleUrlBox.Text = draft.OracleUrl;
        OracleDriverBox.SelectedIndex = (int)draft.OracleDriver;
        OracleInstantClientBox.Text = draft.OracleInstantClientDir;
        OracleReadOnlySwitch.IsOn = draft.OracleReadOnly;
        OracleTransactionBox.SelectedIndex = draft.OracleTransactionControl == OracleTransactionControl.Manual ? 1 : 0;
        OracleKeepAliveBox.Text = draft.OracleKeepAlive;
        OracleAutoDisconnectBox.Text = draft.OracleAutoDisconnect;
        OracleTimeZoneBox.Text = draft.OracleTimeZone;
        OracleStartupScriptBox.Text = draft.OracleStartupScript;
        _tnsAliases = new Dictionary<string, string>();
        OracleTnsChoiceBox.Items.Clear();
        OracleTnsChoiceBox.Visibility = Visibility.Collapsed;
        UpdateOracleFields();
        _fillingOracle = false;
        RefreshOracleUrl();
    }

    // Only the fields the chosen type names, as DataGrip's selector swaps them; the port is never touched.
    private void UpdateOracleFields()
    {
        var type = SelectedOracleType;
        var hostPort = type is OracleConnectionType.Sid or OracleConnectionType.Service
            ? Visibility.Visible
            : Visibility.Collapsed;
        HostLabel.Visibility = hostPort;
        HostBox.Visibility = hostPort;
        PortLabel.Visibility = hostPort;
        PortBox.Visibility = hostPort;
        DatabaseBox.Visibility = type == OracleConnectionType.Service ? Visibility.Visible : Visibility.Collapsed;
        OracleSidBox.Visibility = type == OracleConnectionType.Sid ? Visibility.Visible : Visibility.Collapsed;
        OracleTnsGrid.Visibility = type == OracleConnectionType.Tns ? Visibility.Visible : Visibility.Collapsed;
        var descriptor = type is OracleConnectionType.Tns or OracleConnectionType.LongForm
            ? Visibility.Visible
            : Visibility.Collapsed;
        DescriptorLabel.Visibility = descriptor;
        OracleDescriptorBox.Visibility = descriptor;
        TargetLabel.Text = Strings.Get(type switch
        {
            OracleConnectionType.Sid => "FormTargetSid",
            OracleConnectionType.Tns => "FormTargetTns",
            OracleConnectionType.Service => "FormTargetService",
            _ => "FormTargetDatabase",
        });
        TargetLabel.Visibility = type is OracleConnectionType.LongForm or OracleConnectionType.Url
            ? Visibility.Collapsed
            : Visibility.Visible;
        UpdateOracleDriverInfo();
    }

    private void UpdateOracleDriverInfo()
    {
        var driver = SelectedOracleDriver;
        OracleDriverInfoText.Text = Strings.Get(driver switch
        {
            OracleDriver.Oci => "OracleDriverOciInfo",
            OracleDriver.Oci8 => "OracleDriverOci8Info",
            _ => "OracleDriverThinInfo",
        });
        OracleInstantClientGrid.Visibility = driver == OracleDriver.Thin
            ? Visibility.Collapsed
            : Visibility.Visible;
    }

    private OracleConnectionSpec OracleSpecFromFields() => new()
    {
        Type = SelectedOracleType,
        ServiceName = DatabaseBox.Text,
        Sid = OracleSidBox.Text,
        TnsAlias = OracleTnsAliasBox.Text,
        Descriptor = OracleDescriptorBox.Text,
        Url = OracleUrlBox.Text,
        Driver = SelectedOracleDriver,
    };

    // The URL under the fields follows them, as DataGrip's does; a URL-only connection keeps its own.
    private void RefreshOracleUrl()
    {
        if (_fillingOracle || _draft is not { IsOracle: true } || SelectedOracleType == OracleConnectionType.Url)
        {
            return;
        }

        var port = int.TryParse(PortBox.Text.Trim(), NumberStyles.None, CultureInfo.InvariantCulture, out var number)
            ? number
            : OracleConnectionSpec.DefaultPort;
        _fillingOracle = true;
        OracleUrlBox.Text = OracleSpecFromFields().BuildUrl(HostBox.Text, port);
        _fillingOracle = false;
    }

    private void OnOracleTypeChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_fillingOracle && _draft is { IsOracle: true })
        {
            UpdateOracleFields();
            RefreshOracleUrl();
        }
    }

    private void OnOracleDriverChanged(object sender, SelectionChangedEventArgs e)
    {
        if (!_fillingOracle && _draft is { IsOracle: true })
        {
            UpdateOracleDriverInfo();
            RefreshOracleUrl();
        }
    }

    private void OnOracleFieldsChanged(object sender, TextChangedEventArgs e) => RefreshOracleUrl();

    // A pasted URL fills the fields it names; an unreadable one is left for Validate to name.
    private void OnOracleUrlChanged(object sender, TextChangedEventArgs e)
    {
        if (_fillingOracle || _draft is not { IsOracle: true }
            || SelectedOracleType == OracleConnectionType.Url
            || !OracleConnectionSpec.TryParseUrl(OracleUrlBox.Text, out var parts))
        {
            return;
        }

        _fillingOracle = true;
        OracleTypeBox.SelectedIndex = parts.Type switch
        {
            OracleConnectionType.Sid => 0,
            OracleConnectionType.Tns => 2,
            OracleConnectionType.LongForm => 3,
            OracleConnectionType.Url => 4,
            _ => 1,
        };
        if (parts.Host.Length > 0)
        {
            HostBox.Text = parts.Host;
        }

        if (parts.Port is { } port)
        {
            PortBox.Text = port.ToString(CultureInfo.InvariantCulture);
        }

        DatabaseBox.Text = parts.ServiceName ?? DatabaseBox.Text;
        OracleSidBox.Text = parts.Sid ?? OracleSidBox.Text;
        OracleTnsAliasBox.Text = parts.TnsAlias ?? OracleTnsAliasBox.Text;
        OracleDescriptorBox.Text = parts.Descriptor ?? OracleDescriptorBox.Text;
        if (parts.UserName is { } user)
        {
            UserBox.Text = user;
        }

        if (parts.Password is { } password)
        {
            PasswordInput.Password = password;
        }

        if (parts.Driver is { } driver)
        {
            OracleDriverBox.SelectedIndex = (int)driver;
        }

        UpdateOracleFields();
        _fillingOracle = false;
    }

    private async void OnImportTnsNames(object sender, RoutedEventArgs e)
    {
        var picker = new FileOpenPicker(AppWindow.Id);
        picker.FileTypeFilter.Add(".ora");
        picker.FileTypeFilter.Add("*");
        var result = await picker.PickSingleFileAsync();
        if (result is null)
        {
            return;
        }

        _tnsAliases = OracleConnectionSpec.ParseTnsNames(await File.ReadAllTextAsync(result.Path));
        OracleTnsChoiceBox.Items.Clear();
        foreach (var alias in _tnsAliases.Keys.OrderBy(name => name, StringComparer.OrdinalIgnoreCase))
        {
            OracleTnsChoiceBox.Items.Add(new ComboBoxItem { Content = alias, Tag = alias });
        }

        OracleTnsChoiceBox.Visibility = _tnsAliases.Count > 0 ? Visibility.Visible : Visibility.Collapsed;
        TnsChoiceLabel.Visibility = OracleTnsChoiceBox.Visibility;
        SetStatus(
            _tnsAliases.Count > 0
                ? Strings.Format("OracleTnsImported", _tnsAliases.Count)
                : Strings.Get("OracleTnsNone"),
            _tnsAliases.Count > 0);
    }

    private void OnOracleTnsChoiceChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_fillingOracle || OracleTnsChoiceBox.SelectedItem is not ComboBoxItem { Tag: string alias }
            || !_tnsAliases.TryGetValue(alias, out var descriptor))
        {
            return;
        }

        _fillingOracle = true;
        OracleTnsAliasBox.Text = alias;
        OracleDescriptorBox.Text = descriptor;
        if (OracleConnectionSpec.TryParseDescriptor(descriptor, out var parts))
        {
            if (parts.Host is { } host)
            {
                HostBox.Text = host;
            }

            if (parts.Port is { } port)
            {
                PortBox.Text = port.ToString(CultureInfo.InvariantCulture);
            }
        }

        _fillingOracle = false;
        RefreshOracleUrl();
    }

    // The folder is picked by its oci.dll, which also proves the folder holds an Instant Client.
    private async void OnBrowseInstantClient(object sender, RoutedEventArgs e)
    {
        var picker = new FileOpenPicker(AppWindow.Id);
        picker.FileTypeFilter.Add(".dll");
        picker.FileTypeFilter.Add("*");
        var result = await picker.PickSingleFileAsync();
        if (result is not null)
        {
            OracleInstantClientBox.Text = Path.GetDirectoryName(result.Path) ?? result.Path;
        }
    }

    private async void OnOracleInstantClientDownload(object sender, RoutedEventArgs e) =>
        await Launcher.LaunchUriAsync(
            new Uri("https://www.oracle.com/database/technologies/instant-client/downloads.html"));

    // What a failed test actually tried, so it can be set beside DataGrip's fields; never the password.
    private void ShowOracleDiagnostic(ConnectionDraft draft)
    {
        if (!draft.IsOracle)
        {
            return;
        }

        var record = draft.ToConnection();
        var target = draft.OracleType switch
        {
            OracleConnectionType.Sid => "SID " + draft.OracleSid.Trim(),
            OracleConnectionType.Tns => draft.OracleTnsAlias.Trim(),
            OracleConnectionType.LongForm => OracleConnectionSpec.TryParseDescriptor(draft.OracleDescriptor, out var parts)
                ? parts.ServiceName ?? parts.Sid ?? string.Empty
                : string.Empty,
            OracleConnectionType.Url => OracleConnectionSpec.TryParseUrl(draft.OracleUrl, out var parts)
                ? draft.OracleSpec().WithUrl(parts).BuildUrl(parts.Host, parts.Port)
                : string.Empty,
            _ => draft.Database.Trim(),
        };
        OracleDiagnosticText.Text = Redacted(Strings.Format(
            "OracleTestDiagnostic", draft.OracleType, record.Host, record.Port, target, draft.OracleDriver));
        OracleDiagnosticText.Visibility = Visibility.Visible;
    }

    private void FillEngineDrivers()
    {
        _fillingEngine = true;
        foreach (var section in EngineCatalog.Sections(_workbench.Engines, string.Empty))
        {
            foreach (var engine in section.Engines)
            {
                EngineDriverBox.Items.Add(new ComboBoxItem { Content = engine.DisplayName, Tag = engine.Id });
            }
        }

        _fillingEngine = false;
    }

    // The label column names each field, so the controls keep no header of their own; the
    // automation name carries the same words for a screen reader.
    private void ClearFieldHeaders()
    {
        (Control Control, string Name)[] fields =
        [
            (NameBox, "NameBox.Header"), (HostBox, "HostBox.Header"), (PortBox, "PortBox.Header"),
            (UserBox, "UserBox.Header"), (DatabaseBox, "DatabaseBox.Header"),
            (OracleSidBox, "OracleSidBox.Header"), (OracleTnsAliasBox, "OracleTnsAliasBox.Header"),
            (OracleDescriptorBox, "OracleDescriptorBox.Header"), (OracleUrlBox, "OracleUrlBox.Header"),
            (OracleInstantClientBox, "OracleInstantClientBox.Header"),
            (OracleTimeZoneBox, "OracleTimeZoneBox.Header"),
            (OracleStartupScriptBox, "OracleStartupScriptBox.Header"),
            (OracleKeepAliveBox, "OracleKeepAliveBox.Header"),
            (OracleAutoDisconnectBox, "OracleAutoDisconnectBox.Header"),
            (FileBox, "FileBox.Header"),
        ];
        foreach (var (control, name) in fields)
        {
            if (control is TextBox box)
            {
                box.Header = null;
            }

            Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(control, Strings.Get(name));
        }

        PasswordInput.Header = null;
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(PasswordInput, Strings.Get("PasswordInput.Header"));
        foreach (var combo in new[]
                 {
                     OracleTypeBox, OracleDriverBox, OracleTnsChoiceBox, OracleTransactionBox, ColorBox, AuthBox,
                 })
        {
            combo.Header = null;
        }

        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(ColorBox, Strings.Get("ColorCard.Header"));
    }

    private void ShowTab(int index)
    {
        if (GeneralPanel is null)
        {
            return;
        }

        var tabs = new[] { FormTabGeneral, FormTabOptions, FormTabSshSsl, FormTabSchemas, FormTabAdvanced };
        var panels = new FrameworkElement[] { GeneralPanel, OptionsPanel, SshSslPanel, SchemasPanel, AdvancedPanel };
        for (var each = 0; each < panels.Length; each++)
        {
            panels[each].Visibility = each == index ? Visibility.Visible : Visibility.Collapsed;
        }

        if (!ReferenceEquals(FormTabs.SelectedItem, tabs[index]))
        {
            FormTabs.SelectedItem = tabs[index];
        }

        UpdateTabNotes();
    }

    private void OnFormTabChanged(SelectorBar sender, SelectorBarSelectionChangedEventArgs args)
    {
        var tabs = new[] { FormTabGeneral, FormTabOptions, FormTabSshSsl, FormTabSchemas, FormTabAdvanced };
        var index = Array.IndexOf(tabs, sender.SelectedItem);
        if (index >= 0)
        {
            ShowTab(index);
        }
    }

    // Schemas and Advanced say what the fields hold now; neither stores a choice of its own yet.
    private void UpdateTabNotes()
    {
        if (_engine is not { } engine || _draft is not { } draft)
        {
            return;
        }

        AdvancedDriverText.Text = engine.DefaultPort is { } port
            ? Strings.Format("AdvancedDriver", engine.DisplayName, port)
            : Strings.Format("AdvancedDriverFile", engine.DisplayName);
        SchemasCurrentText.Text = draft.IsFileEngine
            ? Strings.Format("CurrentSchemaFile", FileBox.Text)
            : draft.IsOracle
                ? Strings.Format(
                    "CurrentSchemaOracle",
                    SelectedOracleType == OracleConnectionType.Sid ? OracleSidBox.Text : DatabaseBox.Text,
                    UserBox.Text)
                : Strings.Format("CurrentSchema", DatabaseBox.Text, UserBox.Text);
    }

    // Picking another driver on a new connection keeps what was typed that the new engine can hold.
    private void OnEngineDriverChanged(object sender, SelectionChangedEventArgs e)
    {
        if (_fillingEngine || !_isNew || _draft is null
            || EngineDriverBox.SelectedItem is not ComboBoxItem { Tag: string id }
            || id == _engine?.Id
            || _workbench.Engine(id) is not { } engine)
        {
            return;
        }

        var typed = ReadDraft();
        var draft = ConnectionDraft.New(engine);
        draft.Name = typed.Name;
        draft.UserName = typed.UserName;
        draft.Password = typed.Password;
        draft.PasswordSave = typed.PasswordSave;
        draft.Color = typed.Color;
        draft.GroupId = typed.GroupId;
        if (!draft.IsFileEngine && !typed.IsFileEngine)
        {
            draft.Host = typed.Host;
            draft.Database = typed.Database;
            if (typed.Port != _engine?.DefaultPort?.ToString(CultureInfo.InvariantCulture))
            {
                draft.Port = typed.Port;
            }
        }

        ShowDetails(engine, draft);
    }

    private async void OnHelp(object sender, RoutedEventArgs e) =>
        await Launcher.LaunchUriAsync(new Uri("https://docs.tablepro.app"));

    private void OnEngineSearchChanged(AutoSuggestBox sender, AutoSuggestBoxTextChangedEventArgs args) =>
        FillEngines(sender.Text);

    // A GridView item's name comes from its container, not from the template inside it.
    private static void OnEngineContainerChanging(ListViewBase sender, ContainerContentChangingEventArgs args)
    {
        if (args.Item is EngineChoice choice)
        {
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(args.ItemContainer, choice.AccessibleName);
            Microsoft.UI.Xaml.Automation.AutomationProperties.SetAutomationId(args.ItemContainer, "Engine_" + choice.Engine.Id);
        }
    }

    private void OnEngineClick(object sender, ItemClickEventArgs e)
    {
        if (e.ClickedItem is EngineChoice choice)
        {
            ShowDetails(choice.Engine, ConnectionDraft.New(choice.Engine));
        }
    }

    private void OnUrlFlyoutOpened(object sender, object e)
    {
        UrlBox.Description = null;
        UrlBox.Focus(FocusState.Programmatic);
    }

    private void OnUrlKeyDown(object sender, KeyRoutedEventArgs e)
    {
        if (e.Key == VirtualKey.Enter)
        {
            e.Handled = true;
            ContinueFromUrl();
        }
    }

    private void OnUrlContinue(object sender, RoutedEventArgs e) => ContinueFromUrl();

    private void ContinueFromUrl()
    {
        try
        {
            var parsed = TableProCore.ParseConnectionUrl(UrlBox.Text);
            var engine = _workbench.Engine(parsed.EngineId);
            if (engine is null)
            {
                UrlBox.Description = Strings.Get("Error_url_unknown_scheme");
                return;
            }

            UrlFlyout.Hide();
            ShowDetails(engine, ConnectionDraft.FromUrl(parsed, engine));
        }
        catch (TableProException exception)
        {
            UrlBox.Description = Strings.Error(exception.Error);
        }
    }

    private void OnChangeEngine(object sender, RoutedEventArgs e) => ShowChooser();

    private void OnBack(TitleBar sender, object args) => ShowChooser();

    private void OnEscape(KeyboardAccelerator sender, KeyboardAcceleratorInvokedEventArgs args)
    {
        if (UrlFlyout.IsOpen)
        {
            return;
        }

        args.Handled = true;
        Close();
    }

    private void OnCancel(object sender, RoutedEventArgs e) => Close();

    private async void OnBrowseFile(object sender, RoutedEventArgs e)
    {
        var picker = new FileOpenPicker(AppWindow.Id) { SuggestedStartLocation = PickerLocationId.DocumentsLibrary };
        foreach (var suffix in _engine?.FileSuffixes ?? [])
        {
            picker.FileTypeFilter.Add("." + suffix);
        }

        picker.FileTypeFilter.Add("*");
        var result = await picker.PickSingleFileAsync();
        if (result is not null)
        {
            FileBox.Text = result.Path;
            _createFile = false;
            SetStatus(string.Empty, null);
        }
    }

    private async void OnNewFile(object sender, RoutedEventArgs e)
    {
        var suffixes = _engine?.FileSuffixes ?? [];
        var picker = new FileSavePicker(AppWindow.Id)
        {
            SuggestedStartLocation = PickerLocationId.DocumentsLibrary,
            SuggestedFileName = Strings.Get("NewDatabaseFileName"),
            // A file that is there already is opened as it is, never replaced, so the picker does not ask to replace it.
            ShowOverwritePrompt = false,
        };
        if (suffixes.Count > 0)
        {
            picker.FileTypeChoices.Add(_engine!.DisplayName, suffixes.Select(suffix => "." + suffix).ToList());
        }

        var result = await picker.PickSaveFileAsync();
        if (result is not null)
        {
            FileBox.Text = result.Path;
            _createFile = !File.Exists(result.Path);
            SetStatus(Strings.Get(_createFile ? "NewFileOnConnect" : "NewFileExists"), null);
        }
    }

    private async void OnBrowseKey(object sender, RoutedEventArgs e)
    {
        var picker = new FileOpenPicker(AppWindow.Id);
        picker.FileTypeFilter.Add("*");
        var result = await picker.PickSingleFileAsync();
        if (result is not null)
        {
            SshKeyBox.Text = result.Path;
        }
    }

    private async void OnBrowseCertificate(object sender, RoutedEventArgs e)
    {
        var picker = new FileOpenPicker(AppWindow.Id);
        foreach (var suffix in new[] { ".pem", ".crt", ".cer", ".key", "*" })
        {
            picker.FileTypeFilter.Add(suffix);
        }

        var result = await picker.PickSingleFileAsync();
        if (result is not null && sender is FrameworkElement { Tag: string target } && Root.FindName(target) is TextBox box)
        {
            box.Text = result.Path;
        }
    }

    private async void OnTest(object sender, RoutedEventArgs e)
    {
        if (_busy || !Validate())
        {
            return;
        }

        var draft = ReadDraft();
        if (_createFile)
        {
            SetStatus(Strings.Get("NewFileOnConnect"), null);
            return;
        }

        using var testing = new CancellationTokenSource();
        _testing = testing;
        SetBusy(true);
        SetStatus(Strings.Get("Testing"), null);
        try
        {
            var prompter = new CredentialDialogs(Root);
            var record = draft.ToConnection();
            var replaced = new HashSet<string>(StringComparer.Ordinal);
            while (true)
            {
                try
                {
                    if (_teamCopy is { } team)
                    {
                        await _workbench.Core.TestSharedRowAsync(team.Copy, record, draft.Secrets(), prompter, testing.Token)
                            .ConfigureAwait(true);
                    }
                    else
                    {
                        await _workbench.Core.TestConnectionAsync(record, draft.Secrets(), prompter, testing.Token)
                            .ConfigureAwait(true);
                    }

                    break;
                }
                catch (TableProException exception) when (exception.Error.HostKey is { TrustAllowed: true } key && replaced.Add(key.Host))
                {
                    if (!await prompter.RecoverHostKeyAsync(
                        _workbench.Core, record, exception.Error.HostKey!, testing.Token).ConfigureAwait(true))
                    {
                        throw;
                    }
                }
            }

            SetStatus(Strings.Get("TestSucceeded"), true);
        }
        catch (TableProException exception)
        {
            SetFailure(exception.Error);
            ShowOracleDiagnostic(draft);
        }
        catch (OperationCanceledException)
        {
            SetStatus(string.Empty, null);
        }
        finally
        {
            _testing = null;
            SetBusy(false);
        }
    }

    // OK confirms as DataGrip's does; a new connection also opens, as Connect did before the tabs.
    private async void OnOk(object sender, RoutedEventArgs e) =>
        await SaveAsync(connect: _isNew, apply: false).ConfigureAwait(true);

    private async void OnApply(object sender, RoutedEventArgs e) =>
        await SaveAsync(connect: false, apply: true).ConfigureAwait(true);

    private async Task SaveAsync(bool connect, bool apply)
    {
        if (_busy || !Validate())
        {
            return;
        }

        var draft = ReadDraft();
        SetBusy(true);
        try
        {
            if (_createFile && draft.IsFileEngine)
            {
                await CreateFileAsync(draft).ConfigureAwait(true);
            }

            var secrets = draft.SaveSecrets();
            if (_teamCopy is { } row && _teamDestination is { } destination)
            {
                await PublishTeamEditAsync(row, destination, draft).ConfigureAwait(true);
                return;
            }

            // A new connection lands in the project the Connections page shows; an edit keeps its own.
            draft.ProjectId = _existing is null ? _workbench.ActiveProject : null;
            var saved = await _workbench.Library.SaveAsync(draft.ToConnection(), secrets).ConfigureAwait(true);
            _workbench.NotifyLibraryChanged();
            var changesConnect = _existing is null
                || secrets != ConnectionSecrets.None
                || ConnectionDraft.ChangesConnect(_existing, saved);
            Completed?.Invoke(this, new FormResult(saved, connect, changesConnect));
            if (!apply)
            {
                Close();
                return;
            }

            // Applied: the form now edits what was saved, so a second Apply or OK saves the same connection.
            _existing = saved;
            _isNew = false;
            draft.Id = saved.Id;
            Title = Strings.Get("EditConnectionTitle");
            FormTitleBar.Title = Title;
            FormTitleBar.IsBackButtonVisible = false;
            EngineDriverBox.IsEnabled = false;
            PasswordInput.PlaceholderText = Strings.Get("PasswordKeptPlaceholder");
            SetStatus(Strings.Get("FormApplied"), true);
            SetBusy(false);
        }
        catch (TableProException exception)
        {
            SetFailure(exception.Error);
            SetBusy(false);
        }
    }

    // A publish the team refused keeps the form open with why; one the team took, queued or holds in conflict closes it.
    private async Task PublishTeamEditAsync(TeamConnectionRow row, TeamDestination destination, ConnectionDraft draft)
    {
        draft.GroupId = row.Connection.GroupId;
        draft.ProjectId = row.Connection.ProjectId;
        var outcome = await _workbench.TeamLibrary
            .PublishConnectionEditAsync(destination, row, draft.ToConnection(), TeamSecretChanges(draft))
            .ConfigureAwait(true);
        if (outcome is TeamPublishOutcome.Failed or TeamPublishOutcome.NotWritable or TeamPublishOutcome.SignedOut)
        {
            SetStatus(TeamText.Outcome(outcome), false);
            SetBusy(false);
            return;
        }

        TeamEditCompleted?.Invoke(this, new TeamEditResult(row, outcome));
        Close();
    }

    // A field that still holds what it opened with keeps the team's secret; an emptied one clears it. A field the
    // team's secrets could not fill names nothing until something is typed.
    private List<TeamSecretChange> TeamSecretChanges(ConnectionDraft draft)
    {
        var changes = new List<TeamSecretChange>();
        void Compare(SecretKind kind, bool used, string typed, string? shown)
        {
            if (used && !string.Equals(typed, shown ?? string.Empty, StringComparison.Ordinal))
            {
                changes.Add(new TeamSecretChange(kind, typed));
            }
        }

        Compare(SecretKind.DatabasePassword, !draft.IntegratedAuth, draft.Password, _teamShown?.DatabasePassword);
        Compare(
            SecretKind.SshPassword,
            draft.UseSsh && draft.SshAuth == SshAuthMethod.Password,
            draft.SshPassword,
            _teamShown?.SshPassword);
        return changes;
    }

    private async Task CreateFileAsync(ConnectionDraft draft)
    {
        var path = draft.Database.Trim();
        try
        {
            var session = await _workbench.Core.OpenFileAsync(new FileOpenOptions(path, draft.EngineId, Create: true)).ConfigureAwait(true);
            await session.DisposeAsync().ConfigureAwait(true);
            SetStatus(Strings.Format("FileCreated", Path.GetFileName(path)), true);
        }
        catch (TableProException exception) when (exception.Code == "driver.file_exists")
        {
            // A file made there since it was named opens as it is, as one there when it was named does.
            SetStatus(Strings.Get("NewFileExists"), null);
        }

        _createFile = false;
    }
}
