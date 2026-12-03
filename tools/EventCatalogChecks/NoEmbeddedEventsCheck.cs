using System.Reflection.Metadata;
using System.Reflection.PortableExecutable;

/// <summary>
/// Release safeguard: the desktop app reads event data only from the signed catalog and user-imported packs.
/// Reads manifest resource names from assembly metadata (nothing is executed) and fails if any assembly embeds the
/// retired events bundle (AchievementLabs.LocalEvents.zip) or a signed-catalog snapshot.
/// </summary>
static class NoEmbeddedEventsCheck
{
    public static bool IsEventData(string name) =>
        name.StartsWith("AchievementLabs.LocalEvents", StringComparison.OrdinalIgnoreCase)
        || name.Replace('\\', '/').StartsWith("AchievementLabs.CatalogSnapshot", StringComparison.OrdinalIgnoreCase);

    public static void Run(string[] assemblies)
    {
        if (assemblies.Length == 0) throw new Exception("Pass at least one compiled assembly to inspect.");
        foreach (var path in assemblies)
        {
            using var stream = File.OpenRead(path);
            using var pe = new PEReader(stream);
            var reader = pe.GetMetadataReader();
            var names = reader.ManifestResources.Select(h => reader.GetString(reader.GetManifestResource(h).Name)).ToArray();
            var found = names.Where(IsEventData).ToArray();
            if (found.Length > 0) throw new Exception($"{Path.GetFileName(path)} embeds event data: {string.Join(", ", found)}");
            Console.WriteLine($"PASS: {Path.GetFileName(path)} has {names.Length} resources and no embedded events bundle or catalog snapshot.");
        }
    }
}
