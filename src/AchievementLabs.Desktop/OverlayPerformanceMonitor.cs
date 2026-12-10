using System.Diagnostics;
using System.Globalization;
using Avalonia.Threading;

namespace AchievementLabs.Desktop;

// Samples only while the main window is hidden. Percent is total machine CPU capacity.
internal sealed class OverlayPerformanceMonitor : IDisposable
{
    private readonly Process process = Process.GetCurrentProcess();
    private readonly DispatcherTimer timer = new() { Interval = TimeSpan.FromSeconds(30) };
    private readonly string path = AchievementLabs.Core.AchievementLabsPaths.LocalFile("overlay-performance.csv");
    private DateTimeOffset previousAt;
    private TimeSpan previousCpu;
    private bool running;
    public string Latest { get; private set; } = "No tray samples yet";
    public event Action? Sampled;

    public OverlayPerformanceMonitor() => timer.Tick += (_, _) => Sample("tray");

    public void Start()
    {
        if (running) return;
        running = true;
        process.Refresh();
        previousAt = DateTimeOffset.UtcNow;
        previousCpu = process.TotalProcessorTime;
        Sample("hidden");
        timer.Start();
    }

    public void Stop()
    {
        if (!running) return;
        Sample("restored");
        timer.Stop();
        running = false;
    }

    private void Sample(string phase)
    {
        try
        {
            process.Refresh();
            var now = DateTimeOffset.UtcNow;
            var cpu = process.TotalProcessorTime;
            var elapsed = (now - previousAt).TotalSeconds;
            var percent = elapsed > 0 ? Math.Max(0, (cpu - previousCpu).TotalSeconds / elapsed / Environment.ProcessorCount * 100) : 0;
            previousAt = now;
            previousCpu = cpu;
            var workingMb = process.WorkingSet64 / 1048576.0;
            var privateMb = process.PrivateMemorySize64 / 1048576.0;
            Latest = $"CPU {percent:F1}% · RAM {workingMb:F0} MB";
            Directory.CreateDirectory(Path.GetDirectoryName(path)!);
            if (!File.Exists(path)) File.WriteAllText(path, "utc,phase,cpu_percent,working_set_mb,private_mb" + Environment.NewLine);
            File.AppendAllText(path, string.Join(',', now.ToString("O", CultureInfo.InvariantCulture), phase,
                percent.ToString("F2", CultureInfo.InvariantCulture), workingMb.ToString("F1", CultureInfo.InvariantCulture),
                privateMb.ToString("F1", CultureInfo.InvariantCulture)) + Environment.NewLine);
            Sampled?.Invoke();
        }
        catch (Exception error) { OverlayLog.Write("Performance sample failed: " + error.Message); }
    }

    public void Dispose() { timer.Stop(); process.Dispose(); }
}
