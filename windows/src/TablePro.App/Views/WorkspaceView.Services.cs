using System.Globalization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Controls.Primitives;
using TablePro.App.Model;
using TablePro.App.Services;
using TablePro.Interop;

namespace TablePro.App.Views;

// DataGrip's Services tool window under the explorer, over the state this workspace already holds:
// the database, its engine group, the data source, the schemas it shows and the consoles open on it.
public sealed partial class WorkspaceView
{
    private bool _servicesVisible = true;
    private double _servicesHeight = 168;
    private string _servicesSignature = string.Empty;

    // What a Services row stands for; a schema row ticks the schema in and out of the explorer,
    // a console row selects its tab.
    private sealed record ServicesTreeRow(string Kind, string? Schema, TabViewItem? Tab);

    private void OnRailServices(object sender, RoutedEventArgs e)
    {
        // Services docks under the explorer, so showing it brings the pane back with it.
        if (!ObjectsVisible)
        {
            ToggleObjects();
            if (!_servicesVisible)
            {
                ToggleServices();
            }

            return;
        }

        ToggleServices();
    }

    private void OnServicesHide(object sender, RoutedEventArgs e) => ToggleServices();

    // The console toolbar's Services button reaches the same toggle through the workspace.
    internal void ToggleServices()
    {
        _servicesVisible = !_servicesVisible;
        if (_servicesVisible)
        {
            ServicesRow.Height = new GridLength(_servicesHeight);
            ServicesRow.MinHeight = 72;
            ServicesPane.Visibility = Visibility.Visible;
            ServicesSplitter.Visibility = Visibility.Visible;
            UpdateServices(force: true);
        }
        else
        {
            if (ServicesRow.ActualHeight > 0)
            {
                _servicesHeight = ServicesRow.ActualHeight;
            }

            ServicesRow.MinHeight = 0;
            ServicesRow.Height = new GridLength(0);
            ServicesPane.Visibility = Visibility.Collapsed;
            ServicesSplitter.Visibility = Visibility.Collapsed;
        }

        UpdateRailTools();
    }

    // Rebuilt only when what it shows moved, so a caret or a run's status never redraws the tree.
    private void UpdateServices(bool force = false)
    {
        var consoles = Tabs.TabItems.OfType<TabViewItem>()
            .Where(item => item.Content is QueryTabView)
            .ToList();
        var signature = string.Join(
            "|",
            _connection.Name,
            CurrentDatabase ?? string.Empty,
            _session?.EngineId ?? string.Empty,
            string.Join(",", _allSchemas.Select(schema => schema.Name)),
            string.Join(",", _shownSchemas),
            string.Join(
                ",",
                consoles.Select(item =>
                    ((QueryTabView)item.Content).Title + ":" + ((QueryTabView)item.Content).Transaction)),
            Tabs.SelectedIndex.ToString(CultureInfo.InvariantCulture),
            _session is null ? "off" : "on");
        var active = ActiveTab as QueryTabView;
        var held = active is not null && WorkspaceNotices.Holds(active.Transaction);
        ServicesCommitButton.IsEnabled = held && active!.Transaction != TransactionState.Failed;
        ServicesCommitButton.Opacity = ServicesCommitButton.IsEnabled ? 1 : 0.45;
        ServicesRollbackButton.IsEnabled = held;
        ServicesRollbackButton.Opacity = held ? 1 : 0.45;
        if (!force && signature == _servicesSignature)
        {
            return;
        }

        _servicesSignature = signature;
        ServicesTree.RootNodes.Clear();
        if (_session is null)
        {
            ServicesTree.RootNodes.Add(new TreeViewNode
            {
                Content = ServicesContent(Symbol.DisconnectDrive, _connection.Name, Strings.Get("StatusNotConnected")),
                IsExpanded = true,
            });
            return;
        }

        var database = new TreeViewNode
        {
            Content = ServicesContent(
                Symbol.Library,
                CurrentDatabase ?? _connection.Name,
                Strings.Format("ServicesDatabaseDetail", _shownSchemas.Count, _allSchemas.Count)),
            IsExpanded = true,
        };
        var group = new TreeViewNode
        {
            Content = ServicesContent(Symbol.Folder, _workbench.EngineName(_session.EngineId), null),
            IsExpanded = true,
        };
        var source = new TreeViewNode
        {
            Content = ServicesContent(Symbol.Contact, _connection.Title, _session.Database),
            IsExpanded = true,
        };
        foreach (var schema in _allSchemas)
        {
            source.Children.Add(SchemaNode(schema.Name));
        }

        foreach (var item in consoles)
        {
            var query = (QueryTabView)item.Content;
            var detail = WorkspaceNotices.Holds(query.Transaction) ? query.TxLabel : query.ShownDatabase;
            source.Children.Add(new TreeViewNode
            {
                Content = ServicesContent(
                    Symbol.Document, query.Title, detail, new ServicesTreeRow("console", null, item)),
            });
        }

        group.Children.Add(source);
        database.Children.Add(group);
        ServicesTree.RootNodes.Add(database);
    }

    // A schema row with DataGrip's tick: ticked schemas are the ones the explorer shows.
    private TreeViewNode SchemaNode(string schema)
    {
        var shown = _shownSchemas.Contains(schema, StringComparer.OrdinalIgnoreCase);
        var box = new CheckBox
        {
            Content = schema,
            IsChecked = shown,
            MinWidth = 0,
            MinHeight = 22,
            Padding = new Thickness(4, 0, 0, 0),
        };
        AutomationProperties.SetName(box, Strings.Format("ServicesSchemaName", schema));
        AutomationProperties.SetAutomationId(box, "ServicesSchema_" + schema);
        box.Click += async (_, _) => await ToggleSchemaAsync(schema, box.IsChecked == true).ConfigureAwait(true);
        var panel = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4 };
        panel.Children.Add(new FontIcon
        {
            Glyph = "\uE1D3",
            FontSize = 16,
            VerticalAlignment = VerticalAlignment.Center,
        });
        panel.Children.Add(box);
        panel.Tag = new ServicesTreeRow("schema", schema, null);
        return new TreeViewNode { Content = panel };
    }

    private static StackPanel ServicesContent(Symbol icon, string title, string? detail, object? tag = null)
    {
        var panel = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 4, Tag = tag };
        panel.Children.Add(new Viewbox
        {
            Width = 16,
            Height = 16,
            VerticalAlignment = VerticalAlignment.Center,
            Child = new SymbolIcon(icon),
        });
        panel.Children.Add(new TextBlock { Text = title, VerticalAlignment = VerticalAlignment.Center });
        if (!string.IsNullOrEmpty(detail))
        {
            panel.Children.Add(new TextBlock
            {
                Text = detail,
                VerticalAlignment = VerticalAlignment.Center,
                Style = (Style)Application.Current.Resources["SecondaryCaptionTextBlockStyle"],
            });
        }

        AutomationProperties.SetName(
            panel,
            string.IsNullOrEmpty(detail) ? title : Strings.Format("JoinLabelValue", title, detail));
        return panel;
    }

    private void OnServicesItemInvoked(TreeView sender, TreeViewItemInvokedEventArgs args)
    {
        if (args.InvokedItem is TreeViewNode { Content: FrameworkElement { Tag: ServicesTreeRow row } })
        {
            if (row.Tab is { } tab)
            {
                Tabs.SelectedItem = tab;
                (tab.Content as ITabContent)?.FocusContent();
            }
        }
    }

    // The tick writes the same saved choice the schema picker and the eye write, then the tree reads again.
    private async Task ToggleSchemaAsync(string schema, bool show)
    {
        var picked = _shownSchemas
            .Where(name => !string.Equals(name, schema, StringComparison.OrdinalIgnoreCase))
            .ToList();
        if (show)
        {
            picked.Add(schema);
        }
        else if (picked.Count == 0)
        {
            // The explorer keeps at least one schema, as the eye and the picker keep one.
            UpdateServices(force: true);
            return;
        }

        _workbench.UpdateSettings(settings =>
        {
            var map = new ShownSchemaMap(settings.ShownSchemas)
            {
                [FilterConnection] = picked,
            };
            return settings with { ShownSchemas = map };
        });
        if (_defaultDatabase is not null
            && !picked.Contains(_defaultDatabase, StringComparer.OrdinalIgnoreCase))
        {
            _defaultDatabase = null;
        }

        await LoadTreeAsync(refresh: true).ConfigureAwait(true);
        UpdateServices(force: true);
    }

    private async void OnServicesCommit(object sender, RoutedEventArgs e)
    {
        if (ActiveTab is QueryTabView query)
        {
            await query.CommitTransactionAsync().ConfigureAwait(true);
            UpdateServices(force: true);
        }
    }

    private async void OnServicesRollback(object sender, RoutedEventArgs e)
    {
        if (ActiveTab is QueryTabView query)
        {
            await query.RollBackTransactionAsync().ConfigureAwait(true);
            UpdateServices(force: true);
        }
    }

    // The tool window menu: only commands this workspace can really run now.
    private void OnServicesMenu(object sender, RoutedEventArgs e)
    {
        var menu = new MenuFlyout { Placement = FlyoutPlacementMode.TopEdgeAlignedRight };
        var console = new MenuFlyoutItem
        {
            Text = Strings.Get("ObjectMenuNewQueryConsole"),
            Icon = new SymbolIcon(Symbol.Document),
            IsEnabled = _session is not null,
        };
        console.Click += (_, _) => NewQueryTab();
        menu.Items.Add(console);
        var refresh = new MenuFlyoutItem
        {
            Text = Strings.Get("ObjectMenuRefresh"),
            Icon = new SymbolIcon(Symbol.Refresh),
            IsEnabled = _session is not null,
        };
        refresh.Click += async (_, _) => await RefreshAsync().ConfigureAwait(true);
        menu.Items.Add(refresh);
        if (_session is { Layout: not DatabaseLayout.OneDatabase })
        {
            var schemas = _session.Layout == DatabaseLayout.AsSchemas;
            var pick = new MenuFlyoutItem
            {
                Text = Strings.Get(schemas ? "ServicesPickSchemas" : "ServicesPickDatabase"),
                Icon = new SymbolIcon(Symbol.Filter),
            };
            pick.Click += async (_, _) =>
            {
                if (schemas)
                {
                    await ShowSchemaPickerAsync().ConfigureAwait(true);
                }
                else
                {
                    await ShowDatabaseMenuAsync().ConfigureAwait(true);
                }

                UpdateServices(force: true);
            };
            menu.Items.Add(pick);
        }

        menu.Items.Add(new MenuFlyoutSeparator());
        var hide = new MenuFlyoutItem { Text = Strings.Get("ServicesHide"), Icon = new SymbolIcon(Symbol.Cancel) };
        hide.Click += (_, _) => ToggleServices();
        menu.Items.Add(hide);
        menu.ShowAt(ServicesMenuButton);
    }
}
