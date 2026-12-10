using System.ComponentModel;
using Avalonia;
using Avalonia.Controls;
using Avalonia.Platform;
using Avalonia.Threading;

namespace AchievementLabs.Desktop;

public partial class MainWindow
{
    private OverlayHotkey? overlayHotkey;
    private OverlayWindow? overlay;
    private OverlayLaunchHint? overlayHint;
    private TrayIcon? overlayTray;
    private NativeMenuItem? trayPerformance;
    private OverlayPerformanceMonitor? overlayPerformance;
    private readonly DispatcherTimer overlayGameTimer = new() { Interval = TimeSpan.FromSeconds(20) };
    private bool checkingGame, gameBaselineReady, hiddenToTray;
    private bool resumeEventCatalogue, resumeDlcCatalogue;
    private int missingGameSamples;
    private string? lastGameKey;
    private WindowState restoreWindowState = WindowState.Normal;

    // Windows only; Mac/Linux builds keep their existing window behavior.
    private void StartOverlay()
    {
        if (!OperatingSystem.IsWindows() || AppContext.TryGetSwitch("AchievementLabs.OfflineChecks", out var offline) && offline) return;
        overlayHotkey = OverlayHotkey.TryStart(
            () => Dispatcher.UIThread.Post(ToggleOverlay),
            () => Dispatcher.UIThread.Post(() => overlay?.HideOverlay()));
        if (overlayHotkey is { Registered: false }) model.Notice = "Overlay hotkey Alt+U is already in use by another app.";
        try { StartOverlayTray(); }
        catch (Exception error) { overlayTray?.Dispose(); overlayTray = null; OverlayLog.Write("Tray setup failed: " + error.Message); model.Notice = "The system tray could not start; Alt+U remains available."; }
        overlayGameTimer.Tick += async (_, _) => await CheckForNewGameAsync();
        if (overlayHotkey?.Registered == true) overlayGameTimer.Start();
        Closed += (_, _) =>
        {
            overlayGameTimer.Stop();
            overlayHint?.Close();
            overlayHotkey?.Dispose();
            overlay?.Close();
            overlayPerformance?.Dispose();
            overlayTray?.Dispose();
        };
    }

    private void ToggleOverlay()
    {
        overlayHint?.Hide();
        overlay ??= new OverlayWindow(model, Presentation.AppearanceController.For(this), visible => overlayHotkey?.SetEscapeEnabled(visible));
        if (!overlay.IsVisible && model.OverlayTrayMode && overlayTray != null) HideToTray();
        overlay.Toggle();
    }

    private void StartOverlayTray()
    {
        using var iconStream = AssetLoader.Open(new Uri("avares://AchievementLabs/Assets/achievement-labs.ico"));
        overlayTray = new TrayIcon
        {
            Icon = new WindowIcon(iconStream),
            ToolTipText = "Achievement Labs · Alt+U overlay",
            IsVisible = model.OverlayTrayMode
        };
        var restore = new NativeMenuItem { Header = "Open Achievement Labs" };
        restore.Click += (_, _) => RestoreFromTray();
        var openOverlay = new NativeMenuItem { Header = "Open overlay (Alt+U)" };
        openOverlay.Click += (_, _) => ToggleOverlay();
        trayPerformance = new NativeMenuItem { Header = "No tray samples yet", IsEnabled = false };
        var exit = new NativeMenuItem { Header = "Exit Achievement Labs" };
        exit.Click += (_, _) => Close();
        overlayTray.Menu = new NativeMenu { restore, openOverlay, new NativeMenuItemSeparator(), trayPerformance, new NativeMenuItemSeparator(), exit };
        overlayTray.Clicked += (_, _) => RestoreFromTray();
        TrayIcon.SetIcons(Application.Current!, new TrayIcons { overlayTray });
        overlayPerformance = new OverlayPerformanceMonitor();
        overlayPerformance.Sampled += () =>
        {
            if (trayPerformance != null) trayPerformance.Header = overlayPerformance.Latest;
            if (overlayTray != null) overlayTray.ToolTipText = "Achievement Labs · " + overlayPerformance.Latest;
        };
        PropertyChanged += (_, e) =>
        {
            if (e.Property != WindowStateProperty) return;
            if (WindowState is WindowState.Normal or WindowState.Maximized) restoreWindowState = WindowState;
            else if (WindowState == WindowState.Minimized && model.OverlayTrayMode && overlayTray != null) HideToTray();
        };
        model.PropertyChanged += OverlayPreferenceChanged;
    }

    private void OverlayPreferenceChanged(object? sender, PropertyChangedEventArgs e)
    {
        if (e.PropertyName == nameof(model.OverlayTrayMode))
        {
            if (overlayTray != null) overlayTray.IsVisible = model.OverlayTrayMode || hiddenToTray;
            if (!model.OverlayTrayMode && hiddenToTray) RestoreFromTray();
        }
        if (e.PropertyName == nameof(model.ShowOverlayLaunchHint))
        {
            gameBaselineReady = false;
            if (!model.ShowOverlayLaunchHint) overlayHint?.Hide();
        }
    }

    private void HideToTray()
    {
        if (hiddenToTray) return;
        if (WindowState != WindowState.Minimized) restoreWindowState = WindowState;
        hiddenToTray = true;
        if (overlayTray != null) overlayTray.IsVisible = true;
        resumeEventCatalogue = eventCatalogueTimer.IsEnabled;
        resumeDlcCatalogue = dlcCatalogueTimer.IsEnabled;
        eventCatalogueTimer.Stop();
        dlcCatalogueTimer.Stop();
        xboxPresenceTimer.Interval = TimeSpan.FromSeconds(10);
        WindowState = WindowState.Minimized;
        ShowInTaskbar = false;
        Hide();
        overlayPerformance?.Start();
    }

    private void RestoreFromTray()
    {
        if (!hiddenToTray) { Activate(); return; }
        overlay?.HideOverlay();
        overlayPerformance?.Stop();
        hiddenToTray = false;
        if (resumeEventCatalogue) eventCatalogueTimer.Start();
        if (resumeDlcCatalogue) dlcCatalogueTimer.Start();
        xboxPresenceTimer.Interval = TimeSpan.FromSeconds(2);
        ShowInTaskbar = true;
        WindowState = restoreWindowState == WindowState.Maximized ? WindowState.Maximized : WindowState.Normal;
        Show();
        Activate();
        if (overlayTray != null) overlayTray.IsVisible = model.OverlayTrayMode;
    }

    private async Task CheckForNewGameAsync()
    {
        if (checkingGame || !model.ShowOverlayLaunchHint || overlayHotkey?.Registered != true) return;
        checkingGame = true;
        try
        {
            var game = await model.DetectRunningGameAsync();
            if (!model.ShowOverlayLaunchHint) return;
            var key = game == null ? null : $"{game.Platform}:{game.Id}";
            if (!gameBaselineReady) { gameBaselineReady = true; lastGameKey = key; return; }
            if (game == null)
            {
                if (++missingGameSamples >= 2) lastGameKey = null;
                return;
            }
            missingGameSamples = 0;
            if (key == lastGameKey) return;
            lastGameKey = key;
            if (overlay?.IsVisible == true) return;
            (overlayHint ??= new OverlayLaunchHint()).Display(game);
        }
        catch (Exception error) { OverlayLog.Write("Game launch hint check failed: " + error.Message); }
        finally { checkingGame = false; }
    }
}
