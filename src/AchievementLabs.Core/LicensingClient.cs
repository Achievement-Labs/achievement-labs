using System.Net.Http.Json;
using System.Text.Json;

namespace AchievementLabs.Core;

// PartialTitleIds is optional and also listed in TestingTitleIds, so older builds and catalogs keep working.
public sealed record EventCatalogStatus(string[] TitleIds, string[]? TestingTitleIds, string[] ComingSoonTitleIds, string[]? PartialTitleIds = null, string[]? UnderConstructionTitleIds = null);
public sealed record EventTitleMapping(string[] AchievementIds);
public sealed record EventPayloads(string[] Payloads);

/// <summary>Reads supported event mappings from the private remote catalog without persisting recipes.</summary>
public sealed class EventCatalogClient : IDisposable
{
    private readonly HttpClient http = new()
    {
        BaseAddress = new Uri("https://achievementlabs.org/api/licensing/"),
        Timeout = TimeSpan.FromSeconds(25)
    };
    private static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web);
    private readonly bool useLocal;
    private readonly bool officialCatalog;
    private readonly Func<string?>? directory;
    private LocalEventCatalogue? local;
    private UpstreamEventCatalogue? additions;
    private UpstreamEventCatalogue? custom;
    private string? loadedPath;
    private DateTime loadedTimestamp;
    public EventCatalogClient() { }
    public EventCatalogClient(bool useBundledCatalog, Func<string?>? eventsDirectory = null, bool officialCatalog = false)
    { useLocal = useBundledCatalog; directory = officialCatalog ? null : eventsDirectory; this.officialCatalog = officialCatalog; }
    /// <summary>Official-mode client over an injected signed catalog and custom-pack cache folder (tests).</summary>
    public EventCatalogClient(SignedEventCatalog signedCatalog, string cacheDirectory)
    { useLocal = true; officialCatalog = true; signed = signedCatalog; cacheRoot = cacheDirectory; }
    private readonly string? cacheRoot;
    private string CacheFile(string name) => cacheRoot != null ? Path.Combine(cacheRoot, name) : AchievementLabsPaths.LocalFile(name);
    private LocalEventCatalogue? Local
    {
        get
        {
            // Folder catalogs are for non-official clients only; nothing is embedded in the app.
            if (!useLocal || officialCatalog || directory?.Invoke() is not { } path) return null;
            var stamp = File.GetLastWriteTimeUtc(EventCatalogStorage.IndexPath(path));
            if (local == null || path != loadedPath || stamp != loadedTimestamp) { local = new(path); loadedPath = path; loadedTimestamp = stamp; additions = null; }
            return local;
        }
    }
    // Imported packs layered over a folder catalog (non-official clients only).
    private UpstreamEventCatalogue? Additions => Local is { } catalog ? additions ??= new(
        CacheFile("upstream-event-additions.json"), catalog.ProtectedTitleIds, catalog.Matches, catalog.ReservedTitleIds) : null;
    private UpstreamEventCatalogue? Custom => officialCatalog ? custom ??= new(CacheFile("custom-event-packs-v2.json"), []) : null;
    private bool IsCustom(string id) => officialCatalog && Signed?.IsEventTitle(id) != true && Custom?.KnownTitleIds.Contains(id) == true;
    public IReadOnlyList<EventUpdateSkip> SkippedEntries => officialCatalog
        ? Custom?.SkippedEntries ?? Array.Empty<EventUpdateSkip>()
        : Additions?.SkippedEntries ?? Array.Empty<EventUpdateSkip>();
    private SignedEventCatalog? signed;
    // The only official event source: the signed GitHub catalog and its verified on-disk cache.
    private SignedEventCatalog? Signed => officialCatalog && useLocal ? signed ??= new(AchievementLabsPaths.LocalFile("signed-event-catalog")) : null;

    /// <summary>Stat definitions and template for a title from the verified signed catalog (official mode); null when none are published.</summary>
    public CatalogStatData? CatalogStats(string id) => Signed?.StatData(id);
    public Task<CatalogStatData?> CatalogStatsAsync(string id, CancellationToken ct = default) =>
        Signed?.StatDataAsync(id, ct) ?? Task.FromResult<CatalogStatData?>(null);
    public PublicCatalogClient.Title[] OfficialTitles() => Signed?.DiscoveryTitles() ?? [];

    /// <summary>Revision, source and last error for one title (official mode).</summary>
    public EventTitleCatalogStatus? TitleCatalogStatus(string id)
    {
        if (Signed?.TitleStatus(id) is { } status) return status;
        return IsCustom(id) ? new(id, 0, EventCatalogSource.Custom, null) : null;
    }
    /// <summary>
    /// Fingerprint of the recipe that would currently build this achievement's payloads (mapping + template of the
    /// winning source), used to invalidate a multi-request resume checkpoint after a catalog update. Null when unknown.
    /// </summary>
    public string? PayloadFingerprint(string id, string achievementId)
    {
        try
        {
            if (IsCustom(id)) return "custom:" + Custom!.Fingerprint(id, achievementId);
            if (Signed != null)
                return Signed.Effective(id) is { Enabled: true } t
                    ? "signed:" + EventCheckpoint.Fingerprint(t.Block["Achievements"]?[AchievementLabs.MultiSelect.EventIdMapping.PayloadId(id, achievementId)], t.Template)
                    : null;
            if (Additions?.KnownTitleIds.Contains(id) == true) return "pack:" + Additions.Fingerprint(id, achievementId);
            return Local?.Contains(id) == true ? "local:" + Local.Fingerprint(id, AchievementLabs.MultiSelect.EventIdMapping.PayloadId(id, achievementId)) : null;
        }
        catch (Exception e) when (e is InvalidOperationException or InvalidDataException or KeyNotFoundException or IOException or Newtonsoft.Json.JsonException or ArgumentException) { return null; }
    }
    public string UpstreamStatus => Signed?.Status ?? Additions?.Status ?? "Event catalog unavailable.";
    public Task<int> ImportEventPackAsync(string text, CancellationToken ct) => (Custom ?? Additions ?? throw new InvalidOperationException("Local event data is unavailable.")).ImportPackAsync(text, ct);
    public Dictionary<string, LibraryEventSupport> GetLibrarySupport()
    {
        if (Signed is { } catalog)
        {
            var result = catalog.LibrarySupport();
            if (Custom is { } customCatalog)
                foreach (var (id, item) in customCatalog.LibrarySupport())
                    result.TryAdd(id, item with { FullySupported = false, PartiallySupported = false, UnderConstruction = false, CatalogSource = EventCatalogSource.Custom });
            return result;
        }
        var support = Local?.LibrarySupport() ?? new();
        if (Additions is { } updates) foreach (var item in updates.LibrarySupport()) support[item.Key] = item.Value;
        if (Custom is { } packs) foreach (var item in packs.LibrarySupport().Where(p => IsCustom(p.Key)))
            support[item.Key] = item.Value with { FullySupported = false, PartiallySupported = false, UnderConstruction = false, Note = "Custom event pack; not an official support classification." };
        return support;
    }
    /// <summary>Title ids served by a non-official folder catalog; empty for the official client.</summary>
    public string[] LocalTitleIds => Local?.TitleIds ?? [];
    /// <summary>Refresh official data from the signed catalog, retaining verified data on failure. Folder catalogs never download.</summary>
    public async Task RefreshUpstreamAsync(HttpClient sourceHttp, bool force, CancellationToken ct, bool startup = false)
    {
#if LABS_DEV
        return; // Dev builds stay local-only.
#else
        if (Signed is { } s) await s.RefreshAsync(sourceHttp, force, ct, startup).ConfigureAwait(false);
#endif
    }

    public async Task<EventCatalogStatus> GetCatalogAsync(CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        if (!useLocal) return await SendAsync<EventCatalogStatus>(HttpMethod.Get, "catalog", null, ct);
        if (Signed is { AcceptedRevision: 0 } signed) await signed.EnsureManifestAsync(ct).ConfigureAwait(false);
        var support = GetLibrarySupport();
        return new EventCatalogStatus(
            support.Where(p => p.Value.Available && p.Value.FullySupported).Select(p => p.Key).ToArray(),
            support.Where(p => p.Value.Available && !p.Value.FullySupported).Select(p => p.Key).ToArray(), [],
            support.Where(p => p.Value.Available && p.Value.PartiallySupported && !p.Value.FullySupported).Select(p => p.Key).ToArray(),
            support.Where(p => p.Value.Available && p.Value.UnderConstruction).Select(p => p.Key).ToArray());
    }
    public async Task<EventTitleMapping> GetTitleAsync(string id, CancellationToken ct)
    {
        if (Signed is { AcceptedRevision: 0 } initial) await initial.EnsureManifestAsync(ct).ConfigureAwait(false);
        if (IsCustom(id)) return Custom!.Contains(id) ? Custom.Title(id) : new EventTitleMapping([]);
        if (Signed != null)
            return await Signed.EnsureTitleAsync(id, ct).ConfigureAwait(false) is { Enabled: true } title
                ? await AchievementLabs.MultiSelect.EventIdMapping.NormalizeCatalog(Task.FromResult(SignedEventCatalog.Mapping(title)), id)
                : new EventTitleMapping([]);
        var updates = Additions;
        if (updates?.KnownTitleIds.Contains(id) == true)
            return updates.Contains(id) ? await AchievementLabs.MultiSelect.EventIdMapping.NormalizeCatalog(Task.FromResult(updates.Title(id)), id)
                : new EventTitleMapping([]);
        return await AchievementLabs.MultiSelect.EventIdMapping.NormalizeCatalog(Local?.Contains(id) == true ? Local.TitleAsync(id, ct)
            : SendAsync<EventTitleMapping>(HttpMethod.Get, "titles/" + Uri.EscapeDataString(id), null, ct), id);
    }
    public async Task<EventPayloads> GetPayloadsAsync(string id, string achievementId, string xuid, CancellationToken ct)
    {
#if LABS_UPDATE_TESTING
        if (id == "4294967294") throw new InvalidOperationException("The catalog-update fixture cannot submit telemetry.");
#endif
        if (Signed is { AcceptedRevision: 0 } initial) await initial.EnsureManifestAsync(ct).ConfigureAwait(false);
        if (IsCustom(id)) return await Custom!.PayloadsAsync(id, achievementId, xuid, ct);
        // Read the winning snapshot once: an in-flight achievement finishes on it even if a refresh swaps the catalog.
        if (Signed != null)
            return await Signed.PayloadsAsync(id, AchievementLabs.MultiSelect.EventIdMapping.PayloadId(id, achievementId), xuid, ct);
        var updates = Additions;
        if (updates?.KnownTitleIds.Contains(id) == true)
            return updates.Contains(id) ? await updates.PayloadsAsync(id, achievementId, xuid, ct)
                : throw new InvalidOperationException("Event mapping is disabled for this title.");
        return await (Local?.Contains(id) == true ? Local.PayloadsAsync(id, AchievementLabs.MultiSelect.EventIdMapping.PayloadId(id, achievementId), xuid, ct)
            : SendAsync<EventPayloads>(HttpMethod.Post, "titles/" + Uri.EscapeDataString(id) + "/payloads", new { achievementId = AchievementLabs.MultiSelect.EventIdMapping.PayloadId(id, achievementId), xuid }, ct));
    }

    private async Task<T> SendAsync<T>(HttpMethod method, string path, object? body, CancellationToken ct)
    {
        using var request = new HttpRequestMessage(method, path);
        if (body != null) request.Content = JsonContent.Create(body, options: Json);
        using var response = await http.SendAsync(request, ct);
        if (!response.IsSuccessStatusCode)
        {
            var message = "The event catalog request could not be completed.";
            try
            {
                var error = await response.Content.ReadFromJsonAsync<JsonElement>(Json, ct);
                if (error.TryGetProperty("error", out var value)) message = value.GetString() ?? message;
            }
            catch (JsonException) { }
            throw new HttpRequestException(message, null, response.StatusCode);
        }
        return await response.Content.ReadFromJsonAsync<T>(Json, ct) ?? throw new InvalidDataException("Empty event catalog response.");
    }

    public void Dispose() => http.Dispose();
}
