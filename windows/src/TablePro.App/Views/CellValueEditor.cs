using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using TablePro.App.Services;
using Microsoft.Windows.Storage.Pickers;

namespace TablePro.App.Views;

// One cell's value in a roomy editor, for text the grid's in-place box is too small for. The commit
// is the tab's own, so the core reads the value as a typed edit and a refusal stays in the dialog.
internal static class CellValueEditor
{
    // A cell can hold far more than a TextBox lays out well, as the value viewer's cap says.
    private const int MaximumCharacters = 1_000_000;

    public static async Task ShowAsync(
        FrameworkElement owner, string title, string initial, Func<string, string?> commit)
    {
        ArgumentNullException.ThrowIfNull(owner);
        ArgumentNullException.ThrowIfNull(commit);
        var box = new TextBox
        {
            Text = initial,
            AcceptsReturn = true,
            IsSpellCheckEnabled = false,
            TextWrapping = TextWrapping.Wrap,
            FontFamily = new FontFamily("Cascadia Mono, Consolas, Courier New"),
            Height = 320,
            MinWidth = 560,
        };
        AutomationProperties.SetAutomationId(box, "ValueEditorBox");
        var error = new InfoBar { IsClosable = false, Severity = InfoBarSeverity.Error, IsOpen = false };
        AutomationProperties.SetAutomationId(error, "ValueEditorError");
        var dialog = new ContentDialog
        {
            Title = title,
            Content = new StackPanel { Spacing = 8, Children = { error, box } },
            PrimaryButtonText = Strings.Get("ValueEditorSave"),
            CloseButtonText = Strings.Get("Cancel"),
            DefaultButton = ContentDialogButton.Primary,
        };
        dialog.PrimaryButtonClick += (_, args) =>
        {
            if (commit(box.Text) is { } refusal)
            {
                args.Cancel = true;
                error.Message = refusal;
                error.IsOpen = true;
            }
        };
        await RowEditDialogs.ShowAsync(owner, dialog).ConfigureAwait(true);
    }

    // A text file's whole contents as a cell value, or why it cannot be one.
    public static async Task<(string? Text, string? Error)> LoadTextFileAsync(FrameworkElement owner)
    {
        ArgumentNullException.ThrowIfNull(owner);
        if (owner.XamlRoot is not { } root)
        {
            return (null, null);
        }

        var picker = new FileOpenPicker(root.ContentIslandEnvironment.AppWindowId)
        {
            SuggestedStartLocation = PickerLocationId.DocumentsLibrary,
        };
        picker.FileTypeFilter.Add("*");
        if (await picker.PickSingleFileAsync() is not { } file)
        {
            return (null, null);
        }

        try
        {
            var text = await File.ReadAllTextAsync(file.Path).ConfigureAwait(true);
            return text.Length > MaximumCharacters
                ? (null, Strings.Get("ValueEditorFileTooLarge"))
                : (text, null);
        }
        catch (Exception exception) when (exception is IOException or UnauthorizedAccessException)
        {
            return (null, Strings.Get("ValueEditorFileUnreadable"));
        }
    }
}
