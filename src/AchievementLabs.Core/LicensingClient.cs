using System.Net.Http.Json;
using System.Text.Json;

namespace AchievementLabs.Core;

// PartialTitleIds is optional and also listed in TestingTitleIds, so older builds and catalogs keep working.
public sealed record EventCatalogStatus(string[] TitleIds, string[]? TestingTitleIds, string[] ComingSoonTitleIds, string[]? PartialTitleIds = null);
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
    /// <summary>Official-mode client over injected sources: a signed catalog, an Events/ folder and a cache folder (tests).</summary>
    public EventCatalogClient(SignedEventCatalog signedCatalog, string eventsDirectory, string cacheDirectory)
    { useLocal = true; officialCatalog = true; signed = signedCatalog; directory = () => eventsDirectory; cacheRoot = cacheDirectory; }
    private readonly string? cacheRoot;
    private string CacheFile(string name) => cacheRoot != null ? Path.Combine(cacheRoot, name) : AchievementLabsPaths.LocalFile(name);
    private LocalEventCatalogue? Local
    {
        get
        {
            if (!useLocal) return null;
            var path = directory?.Invoke();
            var stamp = path == null ? default : File.GetLastWriteTimeUtc(EventCatalogStorage.IndexPath(path));
            if (local == null || path != loadedPath || stamp != loadedTimestamp) { local = new(path); loadedPath = path; loadedTimestamp = stamp; additions = null; }
            return local;
        }
    }
    private UpstreamEventCatalogue? Additions => Local is { } catalog ? additions ??= new(
        CacheFile(officialCatalog ? "official-event-catalog-v2.json.br" : "upstream-event-additions.json"),
        officialCatalog ? ["345903534"] : catalog.ProtectedTitleIds, catalog.Matches, catalog.ReservedTitleIds, officialCatalog) : null;
    private UpstreamEventCatalogue? Custom => officialCatalog ? custom ??= new(CacheFile("custom-event-packs-v2.json"), []) : null;
    private bool IsCustom(string id) => officialCatalog && Signed?.Effective(id) == null && Custom?.KnownTitleIds.Contains(id) == true;
    public IReadOnlyList<EventUpdateSkip> SkippedEntries => officialCatalog
        ? Custom?.SkippedEntries ?? Array.Empty<EventUpdateSkip>()
        : Additions?.SkippedEntries ?? Array.Empty<EventUpdateSkip>();
    private SignedEventCatalog? signed;
    private SignedEventCatalog? Signed => officialCatalog && useLocal ? signed ??= new(AchievementLabsPaths.LocalFile("signed-event-catalog"),
        bundledSnapshot: BundledCatalogSnapshot.Present ? BundledCatalogSnapshot.Read : null) : null;

    public PublicCatalogClient.Title[] OfficialTitles() => Signed?.DiscoveryTitles() ?? [];

    /// <summary>Revision, source and last error for one title (official mode).</summary>
    public EventTitleCatalogStatus? TitleCatalogStatus(string id)
    {
        if (Signed?.Effective(id) is { } title)
            return new(id, title.Revision, Signed.EffectiveIsCached(id) ? EventCatalogSource.Catalog : EventCatalogSource.Bundled, Signed.LastError(id));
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
            if (Additions?.KnownTitleIds.Contains(id) == true) return "release:" + Additions.Fingerprint(id, achievementId);
            return Local?.Contains(id) == true ? "local:" + Local.Fingerprint(id, AchievementLabs.MultiSelect.EventIdMapping.PayloadId(id, achievementId)) : null;
        }
        catch (Exception e) when (e is InvalidOperationException or InvalidDataException or KeyNotFoundException or IOException or Newtonsoft.Json.JsonException or ArgumentException) { return null; }
    }
    public string UpstreamStatus => Signed?.Status ?? Additions?.Status ?? "New-title updates unavailable.";
    public Task<int> ImportEventPackAsync(string text, CancellationToken ct) => (Custom ?? Additions ?? throw new InvalidOperationException("Local event data is unavailable.")).ImportPackAsync(text, ct);
    public Dictionary<string, LibraryEventSupport> GetLibrarySupport()
    {
        if (Signed is { } catalog)
        {
            var result = catalog.LibrarySupport();
            if (Custom is { } customCatalog)
                foreach (var (id, item) in customCatalog.LibrarySupport())
                    result.TryAdd(id, item with { FullySupported = false, PartiallySupported = false, CatalogSource = EventCatalogSource.Custom });
            return result;
        }
        var support = Local?.LibrarySupport() ?? new();
        if (Additions is { } updates) foreach (var item in updates.LibrarySupport()) support[item.Key] = item.Value;
        if (Custom is { } packs) foreach (var item in packs.LibrarySupport().Where(p => IsCustom(p.Key)))
            support[item.Key] = item.Value with { FullySupported = false, PartiallySupported = false, Note = "Custom event pack; not an official support classification." };
        return support;
    }
    public string[] BundledTitleIds => Local?.TitleIds ?? [];
    /// <summary>Refresh official data from the signed repository feed, retaining verified data on failure.</summary>
    public async Task RefreshUpstreamAsync(HttpClient sourceHttp, bool force, CancellationToken ct, bool startup = false)
    {
#if LABS_DEV
        return; // Dev builds stay local-only.
#else
        if (Signed is { } s)
        {
            await s.RefreshAsync(sourceHttp, force, ct, startup).ConfigureAwait(false);
            return;
        }
        if (Additions is { } a) await a.RefreshAsync(sourceHttp, force, ct, startup).ConfigureAwait(false);
#endif
    }

    public Task<EventCatalogStatus> GetCatalogAsync(CancellationToken ct)
    {
        ct.ThrowIfCancellationRequested();
        if (!useLocal) return SendAsync<EventCatalogStatus>(HttpMethod.Get, "catalog", null, ct);
        var support = GetLibrarySupport();
        return Task.FromResult(new EventCatalogStatus(
            support.Where(p => p.Value.Available && p.Value.FullySupported).Select(p => p.Key).ToArray(),
            support.Where(p => p.Value.Available && !p.Value.FullySupported).Select(p => p.Key).ToArray(), [],
            support.Where(p => p.Value.Available && p.Value.PartiallySupported && !p.Value.FullySupported).Select(p => p.Key).ToArray()));
    }
    public Task<EventTitleMapping> GetTitleAsync(string id, CancellationToken ct)
    {
        if (IsCustom(id)) return Custom!.Contains(id) ? Task.FromResult(Custom.Title(id)) : Task.FromResult(new EventTitleMapping([]));
        if (Signed != null)
            return Signed.Effective(id) is { Enabled: true } title
                ? AchievementLabs.MultiSelect.EventIdMapping.NormalizeCatalog(Task.FromResult(SignedEventCatalog.Mapping(title)), id)
                : Task.FromResult(new EventTitleMapping([]));
        var updates = Additions;
        if (updates?.KnownTitleIds.Contains(id) == true)
            return updates.Contains(id) ? AchievementLabs.MultiSelect.EventIdMapping.NormalizeCatalog(Task.FromResult(updates.Title(id)), id)
                : Task.FromResult(new EventTitleMapping([]));
        return AchievementLabs.MultiSelect.EventIdMapping.NormalizeCatalog(Local?.Contains(id) == true ? Local.TitleAsync(id, ct)
            : SendAsync<EventTitleMapping>(HttpMethod.Get, "titles/" + Uri.EscapeDataString(id), null, ct), id);
    }
    public Task<EventPayloads> GetPayloadsAsync(string id, string achievementId, string xuid, CancellationToken ct)
    {
#if LABS_UPDATE_TESTING
        if (id == "4294967294") return Task.FromException<EventPayloads>(new InvalidOperationException("The catalog-update fixture cannot submit telemetry."));
#endif
        if (IsCustom(id)) return Custom!.PayloadsAsync(id, achievementId, xuid, ct);
        // Read the winning snapshot once: an in-flight achievement finishes on it even if a refresh swaps the catalog.
        if (Signed != null)
            return Signed.Effective(id) is { Enabled: true } title
                ? SignedEventCatalog.PayloadsAsync(title, AchievementLabs.MultiSelect.EventIdMapping.PayloadId(id, achievementId), xuid, ct)
                : Task.FromException<EventPayloads>(new InvalidOperationException("Event mapping is unavailable for this title."));
        var updates = Additions;
        if (updates?.KnownTitleIds.Contains(id) == true)
            return updates.Contains(id) ? updates.PayloadsAsync(id, achievementId, xuid, ct)
                : Task.FromException<EventPayloads>(new InvalidOperationException("Event mapping is disabled for this title."));
        return Local?.Contains(id) == true ? Local.PayloadsAsync(id, AchievementLabs.MultiSelect.EventIdMapping.PayloadId(id, achievementId), xuid, ct)
            : SendAsync<EventPayloads>(HttpMethod.Post, "titles/" + Uri.EscapeDataString(id) + "/payloads", new { achievementId = AchievementLabs.MultiSelect.EventIdMapping.PayloadId(id, achievementId), xuid }, ct);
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
