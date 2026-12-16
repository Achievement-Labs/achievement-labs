using AchievementLabs.Core;
using Newtonsoft.Json.Linq;

static void Check(bool condition, string message) { if (!condition) throw new Exception(message); }
static async Task Reject(Func<Task> action, string message)
{
    try { await action(); } catch (Exception e) when (e is InvalidDataException or IOException or Newtonsoft.Json.JsonException) { return; }
    throw new Exception("Expected rejection: " + message);
}
static JObject Block() => JObject.Parse("""{"Enabled":true,"FullySupported":false,"Achievements":{"1":{"Request1":{"Id":{"ReplacementType":"Replace","Target":"REPLACEACH","Replacement":"1"}},"Request2":{"Id":{"ReplacementType":"Replace","Target":"REPLACEACH","Replacement":"2"}}}}}""");
static string Template(string id) => """{"name":"Microsoft.XboxLive.TID.Test","data":{"baseData":{"titleId":"ID","name":"Test","serviceConfigId":"11111111-2222-3333-4444-555555555555","userId":"REPLACEXUID","achievement":REPLACEACH}}}""".Replace("TID", "T" + id).Replace("\"ID\"", "\"" + id + "\"");
if (args is ["--profile-catalog"]) { CatalogPerformanceChecks.Run(); return; }
if (args is ["--repeat-catalog", var repeatDirectory]) {
    var catalog = new EventCatalog(repeatDirectory);
    var index = await catalog.ReadIndexAsync();
    var recipes = 0; var sends = 0;
    foreach (var title in index.Properties().Where(p => p.Name.Length <= 10 && uint.TryParse(p.Name, out _))) {
        var block = await catalog.ReadTitleAsync(title.Name);
        foreach (var achievement in ((JObject)block["Achievements"]!).Properties()) {
            sends += (await catalog.BuildPayloadsAsync(title.Name, achievement.Name, "0", DateTime.UnixEpoch)).Count;
            recipes++;
        }
    }
    Console.WriteLine($"PASS: {recipes} affected PR recipes rendered through the strict desktop parser ({sends} payloads). No live requests.");
    return;
}
if (args is ["--reported-mappings", var eventsDirectory]) { await ReportedMappingChecks.RunAsync(eventsDirectory); return; }
if (args is ["--stat-templates", var statDirectory, var statInventory]) { await StatTemplateChecks.RunAsync(statDirectory, statInventory); return; }
if (args is ["--idarb-mappings", var idarbDirectory]) { await IdarbMappingChecks.RunAsync(idarbDirectory); return; }
if (args is ["--no-embedded-events", .. var assemblies]) { NoEmbeddedEventsCheck.Run(assemblies); return; }
var temporary = Path.Combine(Path.GetTempPath(), "labs-catalog-checks-" + Guid.NewGuid().ToString("N"));
if (args is ["--public-api-live"]) { await PublicCatalogChecks.LiveAsync(); return; }
if (args is ["--public-api"]) { await PublicCatalogChecks.RunAsync(); return; }
Directory.CreateDirectory(temporary);
try
{
    var flat = Path.Combine(temporary, "flat"); var split = Path.Combine(temporary, "split");
    Directory.CreateDirectory(flat); Directory.CreateDirectory(Path.Combine(split, "7"));
    var block = Block(); var data = new JObject { ["7"] = block.DeepClone(), ["SupportedTitleIDs"] = new JArray("7") };
    await File.WriteAllTextAsync(Path.Combine(flat, "Data.json"), data.ToString());
    await File.WriteAllTextAsync(Path.Combine(flat, "7.json"), Template("7"));
    await File.WriteAllTextAsync(Path.Combine(split, "7", "Data.json"), data.ToString());
    await File.WriteAllTextAsync(Path.Combine(split, "7", "7.json"), Template("7"));
    var summary = (JObject)block.DeepClone(); summary.Remove("Achievements");
    var index = new JObject { ["7"] = summary, ["9"] = new JObject(), ["SupportedTitleIDs"] = new JArray("7") };
    await File.WriteAllTextAsync(Path.Combine(split, "index.json"), index.ToString());
    var legacy = new EventCatalog(flat); var indexed = new EventCatalog(split);
    Check((await indexed.ReadIndexAsync())["7"]?["Achievements"] == null, "Index contains no mappings");
    var oldBodies = await legacy.BuildPayloadsAsync("7", "1", "0", DateTime.UnixEpoch);
    var newBodies = await indexed.BuildPayloadsAsync("7", "1", "0", DateTime.UnixEpoch);
    Check(oldBodies.SequenceEqual(newBodies) && newBodies.Count == 2, "Ordered multi-request payloads survive migration");
    var repeatDir = Path.Combine(temporary, "repeat"); Directory.CreateDirectory(Path.Combine(repeatDir, "7"));
    var repeatBlock = Block();
    var repeatEntry = (JObject)repeatBlock["Achievements"]!["1"]!;
    repeatEntry.Remove("Request2");
    ((JObject)repeatEntry["Request1"]!)["Repeat"] = new JObject { ["ReplacementType"] = "Repeat", ["Count"] = 1323 };
    await File.WriteAllTextAsync(Path.Combine(repeatDir, "index.json"),
        new JObject { ["7"] = new JObject { ["Enabled"] = true, ["FullySupported"] = false }, ["SupportedTitleIDs"] = new JArray("7") }.ToString());
    await File.WriteAllTextAsync(Path.Combine(repeatDir, "7", "Data.json"),
        new JObject { ["7"] = repeatBlock, ["SupportedTitleIDs"] = new JArray("7") }.ToString());
    await File.WriteAllTextAsync(Path.Combine(repeatDir, "7", "7.json"),
        Template("7").Replace("REPLACEACH", "REPLACEACH,\"seq\":REPLACESEQ"));
    Check((await new EventCatalog(repeatDir).ReadTitleAsync("7"))["Achievements"] is JObject,
        "Repeat operation passes the strict title schema");
    var repeated = await new EventCatalog(repeatDir).BuildPayloadsAsync("7", "1", "0", DateTime.UnixEpoch);
    Check(repeated.Count == 1323 && repeated.Select(body => (long)JObject.Parse(body)["data"]!["baseData"]!["seq"]!).Distinct().Count() == 1323,
        "Repeat Count means total sends with a fresh sequence per send");
    ((JObject)repeatEntry["Request1"]!)["Repeat"]!["Count"] = 0;
    await File.WriteAllTextAsync(Path.Combine(repeatDir, "7", "Data.json"),
        new JObject { ["7"] = repeatBlock, ["SupportedTitleIDs"] = new JArray("7") }.ToString());
    await Reject(async () => { await new EventCatalog(repeatDir).ReadTitleAsync("7"); }, "Invalid Repeat Count");
    await File.WriteAllTextAsync(Path.Combine(flat, "Data.json"), new JObject { ["SupportedTitleIDs"] = new JArray("7"), ["7"] = block.DeepClone() }.ToString());
    Check(!(await CatalogInspector.InspectAsync(flat)).SupportedLast, "Inspector reports legacy ordering errors without throwing");
    // A missing unrelated title file must not prevent reading or using a valid selected title.
    await Reject(async () => { await indexed.ReadTitleAsync("9"); }, "Missing selected title");
    await Reject(async () => { await indexed.ReadTitleAsync("../7"); }, "Path traversal");
    var inspection = await CatalogInspector.InspectAsync(split);
    Check(inspection.Findings.Any(f => f.TitleId == "9") && inspection.Findings.All(f => f.TitleId != "7"), "Inspection reports isolated title failures");
    using (var local = new EventCatalogClient(true, () => split))
    {
        Check((await local.GetTitleAsync("7", default)).AchievementIds.SequenceEqual(new[] { "1" }), "Local indexed route validates");
        var changed = (JObject)data.DeepClone();
        changed["7"]!["Achievements"]!["2"] = changed["7"]!["Achievements"]!["1"]!.DeepClone();
        await File.WriteAllTextAsync(Path.Combine(split, "7", "Data.json"), changed.ToString());
        Check(local.GetLibrarySupport()["7"].Mapped == 2, "Support badges count mappings from the title file, not its index summary");
        Check((await local.GetTitleAsync("7", default)).AchievementIds.Length == 2, "Per-title edits invalidate validation cache without rewriting index");
    }
    async Task Bad(JObject value, string message)
    {
        await File.WriteAllTextAsync(Path.Combine(split, "7", "Data.json"), value.ToString());
        await Reject(async () => { await new EventCatalog(split).ReadTitleAsync("7"); }, message);
    }
    var bad = (JObject)data.DeepClone(); bad["7"]!["Achievements"]!["1"]!["Enabled"] = true; await Bad(bad, "Scalar achievement housekeeping");
    bad = (JObject)data.DeepClone(); bad["7"]!["ResearchStatus"] = "research"; await Bad(bad, "Research title metadata");
    bad = (JObject)data.DeepClone(); bad["7"]!["Achievements"]!["1"]!["Request1"]!["Id"]!["ReplacementType"] = "RawBody"; await Bad(bad, "Unsupported raw payload operation");
    bad = (JObject)data.DeepClone(); bad["SupportedTitleIDs"] = new JArray("8"); await Bad(bad, "Wrong title identity");
    await File.WriteAllTextAsync(Path.Combine(split, "7", "Data.json"), "{\"7\":{},\"7\":{},\"SupportedTitleIDs\":[\"7\"]}");
    await Reject(async () => { await new EventCatalog(split).ReadTitleAsync("7"); }, "Duplicate title keys");
    // The repository's author-maintained catalog, read from disk (nothing is embedded in the app).
    var appEvents = RepoPaths.AppEvents;
    using (var authored = new EventCatalogClient(true, () => appEvents))
    {
        Check(authored.LocalTitleIds.Contains("572802557"), "Nested folder index loaded");
        var mapping = await authored.GetTitleAsync("572802557", default);
        Check(mapping.AchievementIds.Length == 91, "Nested folder mappings and template loaded");
    }
    using (var official = new EventCatalogClient(true, () => flat, officialCatalog: true))
    {
#if LABS_UPDATE_TESTING
        var fixtureBlocked = false;
        try { await official.GetPayloadsAsync("4294967294", "1", "0", default); }
        catch (InvalidOperationException) { fixtureBlocked = true; }
        Check(fixtureBlocked, "Catalog update fixture cannot submit telemetry");
#endif
        Check(!official.GetLibrarySupport().ContainsKey("7"), "Local fixture cannot add an official title.");
        Check(official.LocalTitleIds.Length == 0, "Official client never reads a folder catalog.");
    }
    using (var embedded = new EventCatalogClient(true, () => appEvents))
    {
        var support = embedded.GetLibrarySupport();
        var status = await embedded.GetCatalogAsync(default);
        foreach (var id in new[] { "1041486048", "1144039928", "219630713" })
        {
            Check(support[id].Available && support[id].FullySupported && status.TitleIds.Contains(id), "Confirmed title is supported consistently: " + id);
            Check(LibrarySupportBadge.Resolve(false, true, true, support[id].Available, support[id].FullySupported,
                support[id].Mapped, 700, support[id].PartiallySupported).Kind == "supported", "Counts cannot downgrade confirmed title: " + id);
            Check((await embedded.GetTitleAsync(id, default)).AchievementIds.Length > 0, "Authored mapping available: " + id);
        }
        foreach (var entry in support)
        {
            Check(status.TitleIds.Contains(entry.Key) == (entry.Value.Available && entry.Value.FullySupported), "Access and badge status agree: " + entry.Key);
            Check((status.PartialTitleIds ?? []).Contains(entry.Key) == (entry.Value.Available && entry.Value.PartiallySupported && !entry.Value.FullySupported), "Partial classification agrees: " + entry.Key);
        }
        Console.WriteLine($"PASS: {support.Count} authored title labels match access lists; all three confirmed titles accessible.");
    }
    UpstreamEventCatalogueTests.Run();
    await PreviewFeatureChecks.RunAsync();
    Console.WriteLine("PASS: legacy and indexed catalogs, lazy loading, cache refresh, schema rejection and pack imports. No live requests.");
}
finally { Directory.Delete(temporary, true); }

if (args.Length == 2 && args[0] == "--render")
{
    var catalog = new EventCatalog(args[1]);
    var index = await catalog.ReadIndexAsync();
    int titles = 0, achievements = 0, payloads = 0; var failures = new List<string>();
    foreach (var title in index.Properties().Where(p => p.Name.All(char.IsDigit)))
    {
        var block = await catalog.ReadTitleAsync(title.Name);
        foreach (var achievement in ((JObject)block["Achievements"]!).Properties())
        {
            try { payloads += (await catalog.BuildPayloadsAsync(title.Name, achievement.Name, "0", DateTime.UnixEpoch)).Count; }
            catch (Exception e) { failures.Add(title.Name + "/" + achievement.Name + ": " + e.Message); }
            achievements++;
        }
        titles++;
    }
    Console.WriteLine($"Rendered {titles} titles, {achievements} mappings, {payloads} payloads; {failures.Count} failures. No live requests.");
    Check(failures.Count == 0, string.Join(Environment.NewLine, failures));
}
else if (args.Length == 2)
{
    var original = new EventCatalog(args[0]); var migrated = new EventCatalog(args[1]);
    var before = await original.ReadIndexAsync(); var after = await migrated.ReadIndexAsync();
    Check(JToken.DeepEquals(before["SupportedTitleIDs"], after["SupportedTitleIDs"]), "Supported IDs preserved exactly");
    int titles = 0, achievements = 0, bodies = 0, failed = 0;
    foreach (var property in after.Properties().Where(p => p.Name.All(char.IsDigit)))
    {
        var oldTitle = await original.ReadTitleAsync(property.Name); var newTitle = await migrated.ReadTitleAsync(property.Name);
        Check(((JObject)oldTitle["Achievements"]!).Properties().Select(p => p.Name).SequenceEqual(((JObject)newTitle["Achievements"]!).Properties().Select(p => p.Name)), "Achievement IDs preserved: " + property.Name);
        static JArray Operations(JToken mapping)
        {
            var entry = (JObject)mapping;
            var requests = entry.Properties().First().Value["ReplacementType"] != null ? new[] { entry } : entry.Properties().Select(p => (JObject)p.Value).ToArray();
            return new JArray(requests.Select(request => new JArray(request.Properties().Select(p => p.Value.DeepClone()))));
        }
        foreach (var achievement in ((JObject)newTitle["Achievements"]!).Properties())
        {
            Check(JToken.DeepEquals(Operations(oldTitle["Achievements"]![achievement.Name]!), Operations(achievement.Value)), "Ordered operations preserved: " + property.Name + "/" + achievement.Name);
            try { bodies += (await migrated.BuildPayloadsAsync(property.Name, achievement.Name, "0", DateTime.UnixEpoch)).Count; }
            catch (Exception e) when (e is InvalidDataException or Newtonsoft.Json.JsonException or ArgumentException or InvalidCastException or FormatException or KeyNotFoundException or InvalidOperationException)
            {
                // Report preexisting rendering failures; migration must never introduce a new one.
                bool originalFailed = false;
                try { await original.BuildPayloadsAsync(property.Name, achievement.Name, "0", DateTime.UnixEpoch); } catch { originalFailed = true; }
                Check(originalFailed, "New rendering regression: " + property.Name + "/" + achievement.Name + ": " + e.Message);
                failed++;
            }
            achievements++;
        }
        titles++;
    }
    Console.WriteLine($"PASS: {titles} titles, {achievements} achievement mappings, {bodies} rendered payloads; {failed} preexisting failures, zero new failures. Ordered replacement operations and all supported IDs preserved.");
}
