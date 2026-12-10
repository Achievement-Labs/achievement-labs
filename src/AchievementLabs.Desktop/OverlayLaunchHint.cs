using System.Diagnostics;
using System.Runtime.InteropServices;
using Avalonia;
using Avalonia.Controls;
using Avalonia.Layout;
using Avalonia.Media;
using Avalonia.Threading;

namespace AchievementLabs.Desktop;

// A non-activating, short-lived hint on the game's monitor. It does not capture game input.
internal sealed class OverlayLaunchHint : Window
{
    private readonly TextBlock gameName = new() { FontSize = 14, FontWeight = FontWeight.SemiBold, Foreground = Brushes.White, TextTrimming = TextTrimming.CharacterEllipsis };
    private readonly DispatcherTimer animation = new() { Interval = TimeSpan.FromMilliseconds(16) };
    private readonly Stopwatch clock = new();
    private int startX, endX, y;

    public OverlayLaunchHint()
    {
        Width = 350;
        Height = 82;
        CanResize = false;
        ShowInTaskbar = false;
        ShowActivated = false;
        Focusable = false;
        Topmost = true;
        WindowDecorations = WindowDecorations.None;
        Background = Brushes.Transparent;
        Content = new Border
        {
            Background = new SolidColorBrush(Color.Parse("#102531")),
            BorderBrush = new SolidColorBrush(Color.Parse("#80D6AD")),
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(14),
            Padding = new Thickness(16, 11),
            Child = new StackPanel { Spacing = 3, VerticalAlignment = VerticalAlignment.Center, Children =
            {
                gameName,
                new TextBlock { Text = "Press Alt+U for the Achievement Labs overlay", FontSize = 12, Foreground = new SolidColorBrush(Color.Parse("#91DFB8")) }
            } }
        };
        animation.Tick += (_, _) => Advance();
        Closed += (_, _) => animation.Stop();
    }

    public void Display(OverlayGame game)
    {
        // A regular topmost window cannot appear above an exclusive fullscreen game.
        if (OperatingSystem.IsWindows() && SHQueryUserNotificationState(out var state) == 0 && state == 3) return;
        var foreground = GetForegroundWindow();
        var screen = foreground != IntPtr.Zero && GetWindowRect(foreground, out var rect)
            ? Screens.ScreenFromPoint(new PixelPoint((rect.Left + rect.Right) / 2, (rect.Top + rect.Bottom) / 2))
            : Screens.Primary;
        screen ??= Screens.Primary;
        if (screen == null) return;
        var area = screen.WorkingArea;
        var width = (int)Math.Ceiling(Width * screen.Scaling);
        startX = area.Right + 2;
        endX = area.Right - width - 18;
        y = area.Y + 30;
        gameName.Text = game.Name;
        Position = new PixelPoint(startX, y);
        if (!IsVisible) Show();
        clock.Restart();
        animation.Start();
    }

    private void Advance()
    {
        var seconds = clock.Elapsed.TotalSeconds;
        if (seconds >= 5.1) { animation.Stop(); Hide(); return; }
        var progress = seconds < .35 ? seconds / .35 : seconds < 4.75 ? 1 : 1 - (seconds - 4.75) / .35;
        progress = Math.Clamp(progress, 0, 1);
        progress = 1 - Math.Pow(1 - progress, 3);
        Position = new PixelPoint(startX + (int)Math.Round((endX - startX) * progress), y);
    }

    [StructLayout(LayoutKind.Sequential)] private struct RECT { public int Left, Top, Right, Bottom; }
    [DllImport("user32.dll")] private static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] private static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
    [DllImport("shell32.dll")] private static extern int SHQueryUserNotificationState(out int state);
}
