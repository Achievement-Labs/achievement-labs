using AchievementLabs.Core;

/// <summary>
/// The desktop app gets event data only from the signed catalog and user-imported packs. Guards against the retired
/// embedded events bundle (AchievementLabs.LocalEvents.zip), the bundled signed-catalog snapshot and the
/// release-zip source coming back. Release builds also run tools/EventCatalogChecks --no-embedded-events.
/// </summary>
public static class NoEmbeddedEventDataTests
{
    static void Assert(bool value, string message) { if (!value) throw new Exception(message); }
    public static void Run()
    {
        foreach (var assembly in new[] { typeof(EventCatalog).Assembly, typeof(AchievementLabs.Desktop.MainWindow).Assembly })
        {
            var found = assembly.GetManifestResourceNames().Where(n => n.StartsWith("AchievementLabs.LocalEvents", StringComparison.OrdinalIgnoreCase)
                || n.Replace('\\', '/').StartsWith("AchievementLabs.CatalogSnapshot", StringComparison.OrdinalIgnoreCase)).ToArray();
            Assert(found.Length == 0, assembly.GetName().Name + " embeds event data: " + string.Join(", ", found));
        }
        var core = typeof(EventCatalog).Assembly;
        foreach (var retired in new[] { "BundledEventFiles", "BundledCatalogSnapshot", "ManagedEventCatalog", "CatalogPrecedence" })
            Assert(core.GetType("AchievementLabs.Core." + retired) == null, "Retired bundled/legacy event source is back: " + retired);
        Assert(typeof(UpstreamEventCatalogue).GetMethod("RefreshAsync") == null, "Release-zip refresh is back in the pack store");
        Assert(typeof(SignedEventCatalog).GetConstructors().All(c => c.GetParameters().All(p => p.ParameterType != typeof(Func<string, byte[]?>))),
            "Signed catalog accepts a bundled snapshot again");
        Console.WriteLine("PASS: no embedded events bundle, catalog snapshot or release-zip source; event data comes only from the signed catalog and imported packs.");
    }
}
