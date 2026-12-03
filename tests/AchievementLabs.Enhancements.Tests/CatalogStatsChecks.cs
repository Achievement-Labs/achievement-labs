using System.Security.Cryptography;
using System.Text;
using AchievementLabs.Core;
using AchievementLabs.Desktop.Workflows;
using Newtonsoft.Json.Linq;

/// <summary>
/// The Stats editor takes stat definitions and templates from verified signed-catalog title bundles ("stats" and
/// "template" fields), with no local Events folder and no embedded data; titles without catalog stats show a clear empty state.
/// </summary>
internal static class CatalogStatsChecks
{
    static void Check(bool condition, string message) { if (!condition) throw new Exception(message); }
    internal static async Task RunAsync()
    {
        var root = Path.Combine(Path.GetTempPath(), "labs-catalog-stats-" + Guid.NewGuid().ToString("N"));
        var source = RepoPaths.AppEvents;
        var stats = JObject.Parse(File.ReadAllText(Path.Combine(source, "Stats.json")));
        var index = JObject.Parse(File.ReadAllText(Path.Combine(source, "index.json")));
        using var key = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        var server = new SignedEventCatalogTests.Server(); using var http = new HttpClient(server);
        try
        {
            // Candidate titles: event-based stats with editable definitions, an achievement recipe and a template.
            var candidates = stats.Properties().Where(p => index[p.Name] is JObject && p.Value is JObject t && (bool?)t["Enabled"] != false
                && t["Stats"] is JObject { Count: > 0 } && File.Exists(Path.Combine(source, p.Name, p.Name + ".json"))).Take(25).ToArray();
            Check(candidates.Length > 0, "No repository stat titles to publish in the fixture catalog.");
            var titles = new List<(string, int, byte[]?)>();
            foreach (var c in candidates)
            {
                var block = JObject.Parse(File.ReadAllText(Path.Combine(source, c.Name, "Data.json")))[c.Name]!;
                titles.Add((c.Name, 1, Encoding.UTF8.GetBytes(new JObject { ["titleId"] = c.Name, ["revision"] = 1, ["data"] = block,
                    ["template"] = File.ReadAllText(Path.Combine(source, c.Name, c.Name + ".json")), ["stats"] = c.Value.DeepClone() }.ToString())));
            }
            // A published title with "stats": null exercises the empty state.
            titles.Add(("4294967001", 1, Encoding.UTF8.GetBytes(new JObject { ["titleId"] = "4294967001", ["revision"] = 1,
                ["data"] = JObject.Parse("{\"Enabled\":true,\"FullySupported\":true,\"Achievements\":{\"1\":{\"Id\":{\"ReplacementType\":\"Replace\",\"Target\":\"REPLACEACH\",\"Replacement\":\"1\"}}}}"),
                ["template"] = SignedEventCatalogTests.Template("4294967001"), ["stats"] = null }.ToString())));
            // Stat-only titles: Stats editor data without event mappings ("data": null).
            var statOnly = stats.Properties().Where(p => index[p.Name] == null && p.Value is JObject t && (bool?)t["Enabled"] != false
                && t["Stats"] is JObject { Count: > 0 } && File.Exists(Path.Combine(source, p.Name, p.Name + ".json"))).Take(25).ToArray();
            Check(statOnly.Length > 0, "No repository stat-only titles to publish.");
            var statsTitles = new List<(string, int, byte[])>();
            foreach (var c in statOnly)
                statsTitles.Add(((c.Name, 1, Encoding.UTF8.GetBytes(new JObject { ["titleId"] = c.Name, ["revision"] = 1, ["data"] = null,
                    ["template"] = File.ReadAllText(Path.Combine(source, c.Name, c.Name + ".json")), ["stats"] = c.Value.DeepClone() }.ToString()))));
            SignedEventCatalogTests.Publish(server, key, SignedEventCatalogTests.Catalog(2, titles.ToArray(), statsTitles.ToArray()));
            var signed = new SignedEventCatalog(Path.Combine(root, "signed"), [], key.ExportSubjectPublicKeyInfoPem(), downloadHttp: http);
            await signed.RefreshAsync(http, true);
            foreach (var title in titles) await signed.StatDataAsync(title.Item1);
            foreach (var title in statsTitles) await signed.StatDataAsync(title.Item1);
            using var client = new EventCatalogClient(signed, Path.Combine(root, "cache"));
            Check(signed.StatData("4294967001") == null && signed.StatData("99999") == null, "Titles without catalog stats return no stat data");

            var events = Path.Combine(root, "Events"); // never created: no local folder
            var account = new NativeAccountContext { XAUTH = "synthetic", XUIDOnly = "123", EventsDirectory = events,
                CatalogStats = client.CatalogStats, CatalogStatsAsync = client.CatalogStatsAsync };
            var vm = new StatsEditorViewModel(new NativeNotices(_ => { }), account,
                _ => throw new Exception("Catalog stat loading must not make account API requests."), allowRemoteCatalog: false);
            try
            {
                int loaded = 0;
                foreach (var c in candidates)
                {
                    Check(signed.StatData(c.Name) is { } data && JToken.DeepEquals(data.Stats, c.Value), "Catalog stats match the published bundle: " + c.Name);
                    vm.TitleId = c.Name; vm.RefreshSupport();
                    if (vm.StatModeLabel.Contains("Title-based") || !vm.HasEditableEventData) continue;
                    Check(vm.StatSupportLabel.StartsWith("Supported"), "Catalog template not used for " + c.Name + ": " + vm.StatSupportLabel);
                    await vm.LoadStats();
                    Check(vm.StatItems.Any(s => s.IsEditable && s.IsEventBasedStat && s.TitleId == c.Name), "Catalog stats did not load for " + c.Name);
                    loaded++;
                }
                Check(loaded > 0, "No catalog stat title was loaded by the editor.");
                int statOnlyLoaded = 0;
                foreach (var c in statOnly)
                {
                    Check(signed.StatData(c.Name) != null && !client.GetLibrarySupport().ContainsKey(c.Name), "Stat-only title served for stats but not as event support: " + c.Name);
                    vm.TitleId = c.Name; vm.RefreshSupport();
                    if (vm.StatModeLabel.Contains("Title-based") || !vm.HasEditableEventData) continue;
                    Check(vm.StatSupportLabel.StartsWith("Supported"), "Stat-only template not used for " + c.Name + ": " + vm.StatSupportLabel);
                    await vm.LoadStats();
                    Check(vm.StatItems.Any(s => s.IsEditable && s.IsEventBasedStat && s.TitleId == c.Name), "Stat-only stats did not load for " + c.Name);
                    statOnlyLoaded++;
                }
                Check(statOnlyLoaded > 0, "No stat-only title was loaded by the editor.");
                var coldSigned = new SignedEventCatalog(Path.Combine(root, "cold-signed"), [], key.ExportSubjectPublicKeyInfoPem(), downloadHttp: http);
                await coldSigned.RefreshAsync(http, true);
                using var coldClient = new EventCatalogClient(coldSigned, Path.Combine(root, "cold-cache"));
                var coldAccount = new NativeAccountContext { XAUTH = "synthetic", XUIDOnly = "123", EventsDirectory = events,
                    CatalogStats = coldClient.CatalogStats, CatalogStatsAsync = coldClient.CatalogStatsAsync };
                var coldVm = new StatsEditorViewModel(new NativeNotices(_ => { }), coldAccount,
                    _ => throw new Exception("On-demand catalog stats must not make account API requests."), allowRemoteCatalog: false);
                try
                {
                    var selected = statOnly[0].Name;
                    var beforeSelected = server.TitleDownloads;
                    coldVm.TitleId = selected;
                    await coldVm.LoadStats();
                    Check(server.TitleDownloads == beforeSelected + 1 && coldSigned.StatData(selected) != null,
                        "Loading one stat-only game downloads only its selected signed bundle.");
                }
                finally { coldVm.ReleaseClient(); }
                foreach (var empty in new[] { "4294967001", "4294967002" })
                {
                    vm.TitleId = empty; vm.RefreshSupport();
                    Check(!vm.HasEventData && vm.EventDataInfo == StatsEditorViewModel.NoCatalogStatsMessage
                        && vm.StatSupportLabel == StatsEditorViewModel.NoCatalogStatsMessage, "Empty catalog-stats state for " + empty + ": " + vm.StatSupportLabel);
                }
                Check(!Directory.Exists(events), "Catalog stat loading created a local Events folder.");
                Console.WriteLine($"PASS: {loaded} titles' and {statOnlyLoaded} stat-only titles' stats loaded from signed catalog bundles (no local Events, no embedded data); titles without catalog stats show the empty state. No telemetry sent.");
            }
            finally { vm.ReleaseClient(); }
        }
        finally { if (Directory.Exists(root)) Directory.Delete(root, true); }
    }
}
