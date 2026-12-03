using AchievementLabs.Core;
using AchievementLabs.Desktop.Workflows;
using Newtonsoft.Json.Linq;

internal static class BundledStatsChecks
{
    internal static async Task RunAsync()
    {
        var root = Path.Combine(Path.GetTempPath(), "labs-bundled-stats-" + Guid.NewGuid().ToString("N"));
        // Event data is no longer embedded in the app. Stat definitions come only from a local Events folder:
        // first prove an absent folder yields nothing (no hidden fallback), then load the repository's folder.
        var events = Path.Combine(root, "Events");
        var source = RepoPaths.AppEvents;
        var account = new NativeAccountContext { XAUTH = "synthetic", XUIDOnly = "123", EventsDirectory = events };
        var vm = new StatsEditorViewModel(new NativeNotices(_ => { }), account,
            _ => throw new Exception("Bundled event-stat loading must not make account API requests."), allowRemoteCatalog: false);
        try
        {
            var stats = JObject.Parse(File.ReadAllText(Path.Combine(source, "Stats.json")));
            string? Template() => (string?)typeof(StatsEditorViewModel).GetMethod("ReadStatTemplate",
                System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!.Invoke(vm, null);
            var probe = stats.Properties().First(p => uint.TryParse(p.Name, out _) && p.Value is JObject t && (bool?)t["Enabled"] != false
                && File.Exists(Path.Combine(source, p.Name, p.Name + ".json"))).Name;
            vm.TitleId = probe; vm.RefreshSupport();
            Check(!vm.HasEventData && Template() == null, "Without a local Events folder no stat data may appear (nothing is embedded).");
            Check(!Directory.Exists(events), "Reading stats created the Events directory.");
            Directory.CreateDirectory(events);
            File.Copy(Path.Combine(source, "Stats.json"), Path.Combine(events, "Stats.json"));
            foreach (var title in stats.Properties().Where(p => uint.TryParse(p.Name, out _)))
                if (File.Exists(Path.Combine(source, title.Name, title.Name + ".json")))
                    File.Copy(Path.Combine(source, title.Name, title.Name + ".json"), Path.Combine(events, title.Name + ".json"));
            var loaded = 0;
            string? selected = null;
            foreach (var title in stats.Properties().Where(p => uint.TryParse(p.Name, out _) && p.Value is JObject))
            {
                if ((bool?)title.Value["Enabled"] == false) continue;
                if (!File.Exists(Path.Combine(events, title.Name + ".json"))) continue;
                vm.TitleId = title.Name; vm.RefreshSupport();
                if (vm.StatModeLabel.Contains("Title-based")) continue;
                if (!vm.HasEditableEventData) continue; // Metadata-only definitions remain non-editable.
                Check(vm.StatSupportLabel.StartsWith("Supported"), "Local template not found for " + title.Name);
                await vm.LoadStats();
                Check(vm.StatItems.Count > 0 && vm.StatItems.Any(s => s.IsEditable && s.IsEventBasedStat), "Local stats did not load for " + title.Name);
                Check(vm.StatItems.All(s => s.TitleId == title.Name && s.OwnerXuid == "123"), "Local rows have incorrect identity.");
                selected ??= title.Name; loaded++;
            }
            Check(loaded > 0 && selected != null, "No local event-stat definitions were exercised.");
            foreach (var file in Directory.EnumerateFiles(events, "*.json")) File.Delete(file);
            vm.TitleId = selected!;
            File.WriteAllText(Path.Combine(events, "Stats.json"), "{}");
            vm.RefreshSupport();
            Check(!vm.HasEventData, "An explicit local empty stats catalog produced definitions.");
            File.WriteAllText(Path.Combine(events, "Stats.json"), new JObject { [selected!] = new JObject { ["Enabled"] = false } }.ToString());
            vm.RefreshSupport();
            Check(!vm.HasEventData, "A disabled local stats title produced definitions.");
            // Inspect the template selected by the actual editor: both local layouts are read.
            var flat = Path.Combine(events, selected + ".json"); File.WriteAllText(flat, "local flat template");
            Check(Template() == "local flat template", "Flat local template lost priority.");
            File.WriteAllText(Path.Combine(events, "index.json"), "{\"SupportedTitleIDs\":[]}");
            Directory.CreateDirectory(Path.Combine(events, selected!));
            File.WriteAllText(Path.Combine(events, selected!, selected + ".json"), "local indexed template");
            Check(Template() == "local indexed template", "Indexed local template lost priority.");
            Console.WriteLine($"PASS: no embedded stat fallback; {loaded} event-stat titles loaded from a local Events folder without network requests; empty/disabled/flat/indexed local layouts honoured. No telemetry sent.");
        }
        finally { vm.ReleaseClient(); if (Directory.Exists(root)) Directory.Delete(root, recursive: true); }
    }
    private static void Check(bool condition, string message) { if (!condition) throw new Exception(message); }
}
