using System.Security.Cryptography;
using System.Text;
using System.Text.RegularExpressions;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

namespace AchievementLabs.Core;

/// <summary>Per-title catalog status for the support badges and the Event catalogue status line.</summary>
/// <param name="Source">"catalog" or "custom".</param>
/// <param name="OverridesOfficial">A custom/user mapping is shadowing an official title.</param>
public sealed record EventTitleCatalogStatus(string TitleId, int Revision, string Source, string? LastError, bool OverridesOfficial = false);

public static class EventCatalogSource
{
    public const string Catalog = "catalog", Custom = "custom";
}

/// <summary>A title's stat definitions (its Stats.json entry) and event template, from a verified catalog bundle.</summary>
public sealed record CatalogStatData(JObject Stats, string Template);

public enum CatalogRefreshOutcome { Throttled, Unchanged, Applied, Rejected, Unreachable }

/// <remarks>
/// Revision scale (shared with the catalog builder): the manifest revision is `git rev-list --count` of the catalog
/// repository, and each title's revision is that same global count for the last change touching the title's folder.
/// So a title revision is never above its manifest's revision. Manifests that break this are rejected.
/// </remarks>
/// <summary>
/// Signed catalog published separately from app releases (Achievement-Labs/achievement-labs-catalog).
/// The manifest is verified with an embedded ECDSA P-256 key; title bundles are verified by sha256 and size,
/// validated one at a time, and cached so one bad title never blocks the rest.
/// <para>This is the only source of official event data: nothing is embedded in the exe. Until the first refresh
/// succeeds (or a verified cache from an earlier run loads) the app has no official event data.</para>
/// </summary>
public sealed class SignedEventCatalog
{
    public const string ManifestUrl = "https://achievement-labs.github.io/achievement-labs-catalog/v1/manifest.json";
    /// <summary>Optional second mirror of the same manifest and titles. Empty means no mirror.</summary>
    public const string MirrorManifestUrl = "";
    // Catalog signing public key: ECDSA P-256 SubjectPublicKeyInfo PEM. Public key only.
    // This must match keys/catalog-signing-public.pem in Achievement-Labs/achievement-labs-catalog.
    // The private key exists only as that repo's CATALOG_SIGNING_KEY secret. Rotating the key needs an app release.
    public const string PublicKeyPem = "-----BEGIN PUBLIC KEY-----\n"
        + "MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEiIaqzqlQ/shFS/tYo29/IajITEX4\n"
        + "btn8NSaCx3tCVYWy1fkvBGWWqYIGKg5uouLJ93m5mFNYg8Nk7QfDDUoYEw==\n"
        + "-----END PUBLIC KEY-----";
    // A key containing this marker is never trusted; refresh reports Unreachable and keeps existing data.
    public const string PlaceholderKeyPem = "-----BEGIN PUBLIC KEY-----\nPLACEHOLDER-CATALOG-SIGNING-KEY\n-----END PUBLIC KEY-----";
    public static bool IsPlaceholderKey(string pem) => pem.Contains("PLACEHOLDER", StringComparison.Ordinal);

    // Removed: an accepted manifest later dropped the title. It stays disabled.
    // FromManifest: revision of the signed manifest that vouches for this title's revision, sha256 and size.
    // Stats: the bundle's optional "stats" object (the title's Stats.json entry), null when the catalog publishes none.
    // StatOnly: a bundle with "data": null that carries only Stats editor data. It is never an event/support title.
    internal sealed record Title(string Id, int Revision, string Sha256, string? FileName, bool Enabled, JObject Block, string Template, bool Removed = false, int FromManifest = 0, JObject? Stats = null, bool StatOnly = false);
    private sealed record Failure(string Sha256, string Error);
    // Listed: every title id that appeared in an accepted manifest; ids later dropped become removed tombstones.
    private sealed record Snapshot(int ManifestRevision, string Commit, DateTime CheckedUtc, Dictionary<string, Title> Cached, Dictionary<string, Failure> Failures,
        HashSet<string> Listed, byte[]? ManifestBytes = null, HashSet<string>? StatsListed = null, Dictionary<string, Entry>? Entries = null);

    private readonly string cacheDirectory;
    private readonly string publicKeyPem;
    private readonly string[] manifestUrls;
    private readonly HashSet<string> reserved;
    private static readonly HttpClient DefaultDownloadHttp = new() { Timeout = TimeSpan.FromSeconds(25) };
    private readonly HttpClient downloadHttp;
    private readonly SemaphoreSlim gate = new(1, 1);
    private Snapshot current = new(0, "", DateTime.MinValue, new(StringComparer.Ordinal), new(StringComparer.Ordinal), new(StringComparer.Ordinal));

    public int AcceptedRevision => Volatile.Read(ref current).ManifestRevision;
    public string Status { get; private set; }

    /// <param name="publicKeyPem">Injectable for tests; defaults to <see cref="PublicKeyPem"/>.</param>
    public SignedEventCatalog(string cacheDirectory, IEnumerable<string>? reservedTitleIds = null,
        string? publicKeyPem = null, IEnumerable<string>? manifestUrls = null, HttpClient? downloadHttp = null)
    {
        this.cacheDirectory = cacheDirectory;
        this.publicKeyPem = publicKeyPem ?? PublicKeyPem;
        this.manifestUrls = (manifestUrls ?? [ManifestUrl, MirrorManifestUrl]).Where(u => !string.IsNullOrWhiteSpace(u)).ToArray();
        this.downloadHttp = downloadHttp ?? DefaultDownloadHttp;
        reserved = (reservedTitleIds ?? []).ToHashSet(StringComparer.Ordinal);
        Status = "Signed catalog not checked yet.";
        try { LoadCache(); }
        catch { Status = "Signed catalog cache could not be validated; waiting for the signed catalog."; }
    }

    private string StatePath => Path.Combine(cacheDirectory, "state.json");
    private string TitlePath(string fileName) => Path.Combine(cacheDirectory, "titles", fileName);

    private string ManifestFolder => Path.Combine(cacheDirectory, "manifests");
    private string ManifestPath(int revision) => Path.Combine(ManifestFolder, revision.ToString(System.Globalization.CultureInfo.InvariantCulture) + ".json");

    /// <summary>
    /// Authority comes only from signed manifests kept in the cache (manifests/&lt;rev&gt;.json + .sig), re-verified here.
    /// The rollback floor is the newest verified manifest; each title's revision, sha256 and size come from a verified
    /// manifest. state.json is advisory only (check time, failure messages, ids seen in earlier manifests). If nothing
    /// verifies, the cache is discarded: floor 0 and no official data until the next successful refresh.
    /// </summary>
    private void LoadCache()
    {
        var verified = new SortedDictionary<int, (JObject Manifest, Dictionary<string, Entry> Entries, byte[] Bytes)>();
        if (Directory.Exists(ManifestFolder) && !IsPlaceholderKey(publicKeyPem))
            foreach (var file in Directory.EnumerateFiles(ManifestFolder, "*.json"))
            {
                try
                {
                    if (!int.TryParse(Path.GetFileNameWithoutExtension(file), System.Globalization.NumberStyles.None, System.Globalization.CultureInfo.InvariantCulture, out var rev)) continue;
                    var bytes = File.ReadAllBytes(file);
                    if (!VerifySignature(bytes, File.ReadAllText(file + ".sig").Trim())) continue;
                    var manifest = Parse(Encoding.UTF8.GetString(bytes).TrimStart('\uFEFF'));
                    if ((int?)manifest["revision"] != rev) continue;
                    verified[rev] = (manifest, Entries(manifest).ToDictionary(e => e.Id, e => e.Entry, StringComparer.Ordinal), bytes);
                }
                catch (Exception e) when (IsDataError(e) || e is IOException or UnauthorizedAccessException) { }
            }
        if (verified.Count == 0) { Status = "No verified signed catalog cached yet; event data loads from the signed catalog."; return; }
        var floor = verified.Keys.Max(); var top = verified[floor];
        var state = new JObject();
        try { if (File.Exists(StatePath)) state = Parse(File.ReadAllText(StatePath)); } catch (Exception e) when (IsDataError(e) || e is IOException) { }
        var listed = new HashSet<string>(StringComparer.Ordinal);
        foreach (var v in verified.Values) listed.UnionWith(v.Entries.Keys);
        // Advisory: ids seen in manifests no longer retained. They can only produce removed tombstones (disable), never data.
        foreach (var token in state["listed"] as JArray ?? new JArray()) if (EventCatalogStorage.ValidId(token.ToString())) listed.Add(token.ToString());
        // Stat-only membership (manifest statsTitles) of every listed id: from verified manifests, newest first, then advisory state.
        // It only ever narrows a removed tombstone to "not an event title", so it never grants data.
        var statsListed = new HashSet<string>(StringComparer.Ordinal);
        foreach (var token in state["statsListed"] as JArray ?? new JArray()) if (EventCatalogStorage.ValidId(token.ToString())) statsListed.Add(token.ToString());
        foreach (var (_, v) in verified) foreach (var (eid, e) in v.Entries) { if (e.StatOnly) statsListed.Add(eid); else statsListed.Remove(eid); }
        var cached = new Dictionary<string, Title>(StringComparer.Ordinal);
        var failures = new Dictionary<string, Failure>(StringComparer.Ordinal);
        foreach (var id in listed)
        {
            if (reserved.Contains(id)) continue;
            if (!top.Entries.TryGetValue(id, out var entry)) { cached[id] = Disabled(id, 0) with { Removed = true, FromManifest = floor, StatOnly = statsListed.Contains(id) }; continue; }
            if (!entry.Enabled) { cached[id] = Disabled(id, entry.Revision) with { FromManifest = floor }; continue; }
            // Newest retained manifest whose title file is present and matches (a failed title keeps an older good one).
            foreach (var (rev, v) in verified.Reverse())
            {
                if (!v.Entries.TryGetValue(id, out var e) || !e.Enabled || e.StatOnly != entry.StatOnly) continue;
                try { cached[id] = ParseBundle(id, e, File.ReadAllBytes(TitlePath(e.Path![7..])), rev, validate: false); break; }
                catch (Exception error) when (IsDataError(error) || error is IOException or UnauthorizedAccessException) { }
            }
        }
        foreach (var p in (state["failures"] as JObject ?? new()).Properties())
            if (p.Value is JObject f) failures[p.Name] = new((string?)f["sha256"] ?? "", (string?)f["error"] ?? "Rejected.");
        DateTime checkedUtc = DateTime.MinValue;
        try { checkedUtc = (DateTime?)state["checkedUtc"] ?? DateTime.MinValue; } catch (Exception e) when (IsDataError(e)) { }
        Volatile.Write(ref current, new(floor, (string?)top.Manifest["commit"] ?? "", checkedUtc, cached, failures, listed, top.Bytes, statsListed, top.Entries));
        Status = StatusLine(Volatile.Read(ref current), null);
    }

    // StatOnly: the entry came from the manifest's optional statsTitles map (Stats editor data only, bundle "data": null).
    private sealed record Entry(int Revision, string Sha256, long Size, string? Path, bool Enabled, bool StatOnly = false,
        string Name = "", bool FullySupported = false, bool PartiallySupported = false, int Achievements = 0, bool UnderConstruction = false);
    private static IEnumerable<(string Id, Entry Entry)> Entries(JObject manifest)
    {
        if ((int?)manifest["schema"] != 1) throw new InvalidDataException("Unsupported catalog schema.");
        var manifestRevision = (int?)manifest["revision"] ?? throw new InvalidDataException("Manifest revision missing.");
        if (manifestRevision < 0) throw new InvalidDataException("Invalid manifest revision.");
        var titles = manifest["titles"] as JObject ?? throw new InvalidDataException("Manifest titles are missing.");
        var statsTitles = manifest["statsTitles"] switch { null => new JObject(), JObject o => o, _ => throw new InvalidDataException("Manifest statsTitles must be an object.") };
        if (titles.Count + statsTitles.Count > 5000) throw new InvalidDataException("Title limit exceeded.");
        // Same strictness as any other invalid entry: an id in both maps rejects the whole manifest.
        if (statsTitles.Properties().FirstOrDefault(p => titles.ContainsKey(p.Name)) is { } both)
            throw new InvalidDataException("Title " + both.Name + " is listed in both titles and statsTitles.");
        foreach (var p in statsTitles.Properties())
        {
            if (!EventCatalogStorage.ValidId(p.Name) || p.Value is not JObject t) throw new InvalidDataException("Invalid manifest stats title.");
            var revision = (int?)t["revision"] ?? throw new InvalidDataException("Stats title revision missing.");
            if (revision < 0 || revision > manifestRevision) throw new InvalidDataException("Stats title " + p.Name + " revision " + revision + " is above manifest revision " + manifestRevision + ".");
            var sha = (string?)t["sha256"] ?? ""; var path = (string?)t["path"] ?? ""; var size = (long?)t["size"] ?? -1;
            if (!Regex.IsMatch(sha, "^[0-9a-f]{64}$") || size is < 1 or > 64 * 1024 * 1024
                || !Regex.IsMatch(path, @"^titles/" + p.Name + @"\.[0-9a-f]{12}\.json$"))
                throw new InvalidDataException("Invalid manifest entry for stats title " + p.Name + ".");
            yield return (p.Name, new(revision, sha, size, path, true, StatOnly: true, Name: (string?)t["name"] ?? p.Name));
        }
        foreach (var p in titles.Properties())
        {
            if (!EventCatalogStorage.ValidId(p.Name) || p.Value is not JObject t) throw new InvalidDataException("Invalid manifest title.");
            var revision = (int?)t["revision"] ?? throw new InvalidDataException("Title revision missing.");
            if (revision < 0 || revision > manifestRevision) throw new InvalidDataException("Title " + p.Name + " revision " + revision + " is above manifest revision " + manifestRevision + ".");
            var enabled = (bool?)t["enabled"] ?? throw new InvalidDataException("Title enabled flag missing.");
            if (!enabled) { yield return (p.Name, new(revision, "", 0, null, false, Name: (string?)t["name"] ?? p.Name)); continue; }
            var sha = (string?)t["sha256"] ?? ""; var path = (string?)t["path"] ?? ""; var size = (long?)t["size"] ?? -1;
            if (!Regex.IsMatch(sha, "^[0-9a-f]{64}$") || size is < 1 or > 64 * 1024 * 1024
                || !Regex.IsMatch(path, @"^titles/" + p.Name + @"\.[0-9a-f]{12}\.json$"))
                throw new InvalidDataException("Invalid manifest entry for title " + p.Name + ".");
            yield return (p.Name, new(revision, sha, size, path, true, Name: (string?)t["name"] ?? p.Name,
                FullySupported: (bool?)t["fullySupported"] == true, PartiallySupported: (bool?)t["partiallySupported"] == true,
                Achievements: (int?)t["achievements"] ?? 0, UnderConstruction: (bool?)t["underConstruction"] == true));
        }
    }

    private static Title Disabled(string id, int revision) =>
        new(id, revision, "", null, false, new JObject { ["Enabled"] = false, ["FullySupported"] = false, ["Achievements"] = new JObject() }, "");

    private static Title ParseBundle(string id, Entry entry, byte[] bytes, int fromManifest, bool validate = true)
    {
        if (bytes.LongLength != entry.Size) throw new InvalidDataException("Title size mismatch.");
        if (Convert.ToHexString(SHA256.HashData(bytes)).ToLowerInvariant() != entry.Sha256) throw new InvalidDataException("Title sha256 mismatch.");
        var bundle = Parse(new UTF8Encoding(false, true).GetString(bytes).TrimStart('﻿'));
        if ((string?)bundle["titleId"] != id || (int?)bundle["revision"] != entry.Revision) throw new InvalidDataException("Title identity or revision mismatch.");
        var template = bundle["template"]?.Type == JTokenType.String ? (string)bundle["template"]! : throw new InvalidDataException("Title template is missing.");
        if (bundle["stats"] is { } stats && stats.Type is not (JTokenType.Object or JTokenType.Null)) throw new InvalidDataException("Invalid title stats.");
        var data = bundle["data"];
        if (entry.StatOnly != (data is { Type: JTokenType.Null }))
            throw new InvalidDataException(entry.StatOnly ? "A statsTitles bundle must have \"data\": null." : "A titles bundle must carry event data.");
        if (entry.StatOnly)
        {
            // Stat-only title: valid only with a stats object and a non-empty template. Never carries event mappings.
            if (bundle["stats"] is not JObject statOnly) throw new InvalidDataException("Stat-only title has no stats.");
            if (string.IsNullOrWhiteSpace(template)) throw new InvalidDataException("Stat-only title template is empty.");
            return new(id, entry.Revision, entry.Sha256, entry.Path![7..], true, new JObject { ["Enabled"] = false, ["FullySupported"] = false, ["Achievements"] = new JObject() },
                template, FromManifest: fromManifest, Stats: statOnly, StatOnly: true);
        }
        var block = data as JObject ?? throw new InvalidDataException("Title data is missing.");
        EventCatalogSchema.ValidateTitle(block);
        if ((bool?)block["Enabled"] == false) throw new InvalidDataException("Enabled title bundle carries a disabled block.");
        if (validate) UpstreamEventCatalogue.ValidateAsync(id, block, template, CancellationToken.None, officialCatalog: true).GetAwaiter().GetResult();
        return new(id, entry.Revision, entry.Sha256, entry.Path![7..], true, block, template, FromManifest: fromManifest, Stats: bundle["stats"] as JObject);
    }

    internal Title? Cached(string id) => Volatile.Read(ref current).Cached.GetValueOrDefault(id);
    public string? LastError(string id) => Volatile.Read(ref current).Failures.GetValueOrDefault(id)?.Error;
    /// <summary>Event (non stat-only) title ids, including disabled and removed ones.</summary>
    public string[] KnownTitleIds
    {
        get
        {
            var snapshot = Volatile.Read(ref current);
            return (snapshot.Entries ?? []).Where(p => !p.Value.StatOnly).Select(p => p.Key)
                .Concat(snapshot.Cached.Where(p => p.Value.Removed && !p.Value.StatOnly).Select(p => p.Key)).Distinct(StringComparer.Ordinal).ToArray();
        }
    }
    public bool IsEventTitle(string id)
    {
        var snapshot = Volatile.Read(ref current);
        return snapshot.Entries?.GetValueOrDefault(id) is { StatOnly: false }
            || snapshot.Cached.GetValueOrDefault(id) is { Removed: true, StatOnly: false };
    }
    public EventTitleCatalogStatus? TitleStatus(string id)
    {
        var snapshot = Volatile.Read(ref current);
        if (snapshot.Entries?.GetValueOrDefault(id) is { StatOnly: false } entry)
            return new(id, entry.Revision, EventCatalogSource.Catalog, snapshot.Failures.GetValueOrDefault(id)?.Error);
        return snapshot.Cached.GetValueOrDefault(id) is { Removed: true, StatOnly: false } removed
            ? new(id, removed.Revision, EventCatalogSource.Catalog, null) : null;
    }
    public string[] FailedTitleIds => Volatile.Read(ref current).Failures.Keys.OrderBy(x => x, StringComparer.Ordinal).ToArray();

    /// <summary>The verified signed-catalog event title (last good version on per-title failure), or null when unknown or stat-only.</summary>
    internal Title? Effective(string id) => Cached(id) is { StatOnly: false } t ? t : null;
    /// <summary>Stat definitions and template from the verified title bundle (event or stat-only); null when unknown, disabled or without stats.</summary>
    public CatalogStatData? StatData(string id) =>
        Cached(id) is { Enabled: true, Removed: false, Stats: { } stats } t ? new((JObject)stats.DeepClone(), t.Template) : null;

    internal PublicCatalogClient.Title[] DiscoveryTitles() => (Volatile.Read(ref current).Entries ?? [])
        .Where(p => p.Value.Enabled && !p.Value.StatOnly).Select(p =>
        {
            var (id, entry) = p;
            var metadata = XboxTitleCatalog.Find(id);
            return new PublicCatalogClient.Title(id, entry.Name.Length > 0 ? entry.Name : metadata?.Name ?? id, [],
                metadata?.Platforms ?? [], entry.FullySupported ? "Supported" : entry.PartiallySupported ? "PartiallySupported" : "Testing",
                true, entry.Achievements, metadata?.TotalAchievements)
                { AchievementsType = metadata?.AchievementsType, StatsType = metadata?.StatsType };
        }).OrderBy(t => t.Name, StringComparer.OrdinalIgnoreCase).ThenBy(t => t.TitleId).ToArray();

    internal static LibraryEventSupport Support(Title title) => new(title.Enabled, (bool?)title.Block["FullySupported"] == true,
        (title.Block["Achievements"] as JObject)?.Count ?? 0, PartiallySupported: (bool?)title.Block["PartiallySupported"] == true);
    public Dictionary<string, LibraryEventSupport> LibrarySupport()
    {
        var snapshot = Volatile.Read(ref current);
        var result = (snapshot.Entries ?? []).Where(p => !p.Value.StatOnly).ToDictionary(p => p.Key, p =>
            new LibraryEventSupport(p.Value.Enabled, p.Value.FullySupported, p.Value.Achievements,
                PartiallySupported: p.Value.PartiallySupported, UnderConstruction: p.Value.UnderConstruction) { CatalogRevision = p.Value.Revision,
                    CatalogSource = EventCatalogSource.Catalog, CatalogError = snapshot.Failures.GetValueOrDefault(p.Key)?.Error });
        foreach (var (id, title) in snapshot.Cached.Where(p => p.Value.Removed && !p.Value.StatOnly))
            result.TryAdd(id, Support(title) with { CatalogRevision = title.Revision, CatalogSource = EventCatalogSource.Catalog });
        return result;
    }

    internal static EventTitleMapping Mapping(Title title) => new(((JObject)title.Block["Achievements"]!).Properties().Select(p => p.Name).ToArray());
    internal static async Task<EventPayloads> PayloadsAsync(Title title, string achievementId, string xuid, CancellationToken ct)
    {
        if (!title.Enabled) throw new InvalidOperationException("Event mapping is disabled for this title.");
        var catalog = new EventCatalog(new JObject { [title.Id] = title.Block, ["SupportedTitleIDs"] = new JArray(title.Id) },
            (_, token) => { token.ThrowIfCancellationRequested(); return Task.FromResult(title.Template); });
        return new((await catalog.BuildPayloadsAsync(title.Id, achievementId, xuid, DateTime.UtcNow, ct).ConfigureAwait(false)).ToArray());
    }
    public async Task<EventPayloads> PayloadsAsync(string id, string achievementId, string xuid, CancellationToken ct) =>
        await EnsureTitleAsync(id, ct).ConfigureAwait(false) is { Enabled: true } title
            ? await PayloadsAsync(title, achievementId, xuid, ct).ConfigureAwait(false)
            : throw new InvalidOperationException("Event mapping is unavailable for this title.");

    /// <summary>Fetches one selected bundle after checking its signed manifest entry. A missing cache file is retried.</summary>
    internal async Task<Title?> EnsureTitleAsync(string id, CancellationToken ct = default)
    {
        if (AcceptedRevision == 0) await RefreshAsync(downloadHttp, startup: true, ct: ct).ConfigureAwait(false);
        await gate.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            var snapshot = Volatile.Read(ref current);
            if (reserved.Contains(id) || snapshot.Entries?.GetValueOrDefault(id) is not { } entry)
                return Effective(id);
            if (!entry.Enabled) return Effective(id);
            var old = snapshot.Cached.GetValueOrDefault(id);
            if (old is { Enabled: true } && old.Sha256 == entry.Sha256 && old.StatOnly == entry.StatOnly) return old;
            Exception? last = null;
            foreach (var manifestUrl in manifestUrls)
            {
                try
                {
                    var baseUrl = manifestUrl[..(manifestUrl.LastIndexOf('/') + 1)];
                    var bytes = await ReadBytesAsync(downloadHttp, baseUrl + entry.Path, checked((int)entry.Size), ct).ConfigureAwait(false);
                    var title = ParseBundle(id, entry, bytes, snapshot.ManifestRevision);
                    Directory.CreateDirectory(Path.Combine(cacheDirectory, "titles"));
                    await WriteAtomicAsync(TitlePath(title.FileName!), bytes, ct).ConfigureAwait(false);
                    var cached = new Dictionary<string, Title>(snapshot.Cached, StringComparer.Ordinal) { [id] = title };
                    var failures = new Dictionary<string, Failure>(snapshot.Failures, StringComparer.Ordinal); failures.Remove(id);
                    var next = snapshot with { Cached = cached, Failures = failures };
                    await SaveStateAsync(next, ct).ConfigureAwait(false);
                    Volatile.Write(ref current, next);
                    PruneTitleFiles(next);
                    Status = StatusLine(next, 1);
                    return title;
                }
                catch (OperationCanceledException) when (ct.IsCancellationRequested) { throw; }
                catch (Exception e) when (IsDataError(e) || e is HttpRequestException or IOException or UnauthorizedAccessException or TaskCanceledException)
                { last = e; }
            }
            var reason = last is HttpRequestException h ? $"HTTP {(int?)h.StatusCode}" : last is TaskCanceledException ? "HTTP timeout" : last?.Message ?? "no catalog URL configured";
            var failedTitles = new Dictionary<string, Failure>(snapshot.Failures, StringComparer.Ordinal) { [id] = new(entry.Sha256, reason) };
            var failedSnapshot = snapshot with { Failures = failedTitles };
            try { await SaveStateAsync(failedSnapshot, ct).ConfigureAwait(false); } catch (IOException) { }
            Volatile.Write(ref current, failedSnapshot);
            Status = StatusLine(failedSnapshot, 0);
            if (old is { Removed: false }) return old;
            throw new InvalidOperationException($"Could not load the signed event catalog title {id}: {reason}", last);
        }
        finally { gate.Release(); }
    }

    public async Task<CatalogStatData?> StatDataAsync(string id, CancellationToken ct = default)
    {
        await EnsureTitleAsync(id, ct).ConfigureAwait(false);
        return StatData(id);
    }

    internal Task<CatalogRefreshOutcome> EnsureManifestAsync(CancellationToken ct = default) =>
        AcceptedRevision == 0 ? RefreshAsync(downloadHttp, startup: true, ct: ct)
            : Task.FromResult(CatalogRefreshOutcome.Unchanged);

    /// <summary>
    /// Fetches and verifies only the manifest. A selected title is downloaded by EnsureTitleAsync when needed.
    /// </summary>
    public async Task<CatalogRefreshOutcome> RefreshAsync(HttpClient http, bool force = false, CancellationToken ct = default, bool startup = false)
    {
        await gate.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            var previous = Volatile.Read(ref current);
            if (!force && !startup && DateTime.UtcNow - previous.CheckedUtc < TimeSpan.FromSeconds(55)) return CatalogRefreshOutcome.Throttled;
            byte[]? manifestBytes = null; string? signature = null; string? baseUrl = null; string unreachable = "no catalog URL configured";
            foreach (var url in manifestUrls)
            {
                try
                {
                    manifestBytes = await ReadBytesAsync(http, url, 8 * 1024 * 1024, ct).ConfigureAwait(false);
                    signature = Encoding.ASCII.GetString(await ReadBytesAsync(http, url + ".sig", 4096, ct).ConfigureAwait(false)).Trim();
                    baseUrl = url[..(url.LastIndexOf('/') + 1)]; break;
                }
                catch (Exception e) when (e is HttpRequestException or InvalidDataException || e is TaskCanceledException && !ct.IsCancellationRequested)
                { manifestBytes = null; unreachable = e is HttpRequestException h ? $"HTTP {(int?)h.StatusCode}" : e is TaskCanceledException ? "HTTP timeout" : e.Message; }
            }
            if (manifestBytes == null || signature == null || baseUrl == null)
            { Status = $"Signed catalog unreachable ({unreachable}); existing data retained."; return CatalogRefreshOutcome.Unreachable; }
            if (IsPlaceholderKey(publicKeyPem))
            { Status = "Signed catalog signing key is not configured in this build; existing data retained."; return CatalogRefreshOutcome.Unreachable; }
            if (!VerifySignature(manifestBytes, signature))
            { Status = "Signed catalog rejected: bad manifest signature. Existing data retained."; return CatalogRefreshOutcome.Rejected; }

            var manifest = Parse(Encoding.UTF8.GetString(manifestBytes).TrimStart('﻿'));
            var revision = (int?)manifest["revision"] ?? throw new InvalidDataException("Manifest revision missing.");
            if (revision < previous.ManifestRevision)
            { Status = $"Signed catalog rejected: revision {revision} is older than accepted revision {previous.ManifestRevision}. Existing data retained."; return CatalogRefreshOutcome.Rejected; }
            if (revision == previous.ManifestRevision && previous.ManifestBytes is { } accepted && !accepted.AsSpan().SequenceEqual(manifestBytes))
            { Status = $"Signed catalog rejected: revision {revision} was republished with different content. Existing data retained."; return CatalogRefreshOutcome.Rejected; }
            if (previous.Failures.Count == 0 && previous.ManifestBytes is { } prior && prior.AsSpan().SequenceEqual(manifestBytes))
            {
                var checkedSnapshot = previous with { CheckedUtc = DateTime.UtcNow };
                Volatile.Write(ref current, checkedSnapshot);
                Status = StatusLine(checkedSnapshot, 0);
                return CatalogRefreshOutcome.Unchanged;
            }
            var entries = Entries(manifest).ToDictionary(e => e.Id, e => e.Entry, StringComparer.Ordinal);

            var cached = new Dictionary<string, Title>(StringComparer.Ordinal);
            var failures = new Dictionary<string, Failure>(StringComparer.Ordinal);
            foreach (var (id, entry) in entries)
            {
                ct.ThrowIfCancellationRequested();
                if (reserved.Contains(id)) continue;
                var old = previous.Cached.GetValueOrDefault(id);
                if (!entry.Enabled) { cached[id] = Disabled(id, entry.Revision) with { FromManifest = revision }; continue; }
                if (old is { Removed: false } && old.StatOnly == entry.StatOnly) cached[id] = old;
                if (previous.Failures.GetValueOrDefault(id) is { } failed && failed.Sha256 == entry.Sha256) failures[id] = failed;
            }
            // A title dropped after appearing in an accepted manifest counts as disabled (old official behaviour):
            // it is kept as a removed tombstone. Tombstones are computed against every id listed by any accepted manifest,
            // cached or not, so a title that failed every download is still disabled after the catalog drops it.
            var inManifest = entries.Keys.ToHashSet(StringComparer.Ordinal);
            var listed = new HashSet<string>(previous.Listed, StringComparer.Ordinal); listed.UnionWith(inManifest);
            // Stat-only membership persists for dropped ids so their tombstones never become event titles (also across restarts).
            var statsListed = new HashSet<string>(previous.StatsListed ?? [], StringComparer.Ordinal);
            foreach (var (eid, e) in entries) { if (e.StatOnly) statsListed.Add(eid); else statsListed.Remove(eid); }
            foreach (var gone in listed.Where(id => !inManifest.Contains(id) && !reserved.Contains(id)))
                cached[gone] = Disabled(gone, previous.Cached.GetValueOrDefault(gone)?.Revision ?? 0) with { Removed = true, FromManifest = revision,
                    StatOnly = statsListed.Contains(gone) }; // a dropped stat-only title stays out of event support
            var next = new Snapshot(revision, (string?)manifest["commit"] ?? "", DateTime.UtcNow, cached, failures, listed, manifestBytes, statsListed, entries);
            Directory.CreateDirectory(ManifestFolder);
            await WriteAtomicAsync(ManifestPath(revision) + ".sig", Encoding.ASCII.GetBytes(signature), ct).ConfigureAwait(false);
            await WriteAtomicAsync(ManifestPath(revision), manifestBytes, ct).ConfigureAwait(false);
            await SaveStateAsync(next, ct).ConfigureAwait(false);
            Volatile.Write(ref current, next);
            PruneTitleFiles(next);
            Status = StatusLine(next, 0);
            return revision == previous.ManifestRevision && failures.Count == previous.Failures.Count
                ? CatalogRefreshOutcome.Unchanged : CatalogRefreshOutcome.Applied;
        }
        catch (OperationCanceledException) when (ct.IsCancellationRequested) { throw; }
        catch (Exception e) when (IsDataError(e))
        { Status = $"Signed catalog rejected: {e.Message} Existing data retained."; return CatalogRefreshOutcome.Rejected; }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException)
        { Status = $"Signed catalog could not be saved: {e.Message} Existing data retained."; return CatalogRefreshOutcome.Rejected; }
        finally { gate.Release(); }
    }

    private string StatusLine(Snapshot s, int? downloaded)
    {
        var line = $"Catalog revision {s.ManifestRevision}";
        line += $" · {s.Cached.Count(t => t.Value.Enabled):N0} cached titles";
        if (downloaded is { } d) line += $" · {d:N0} downloaded";
        if (s.Failures.Count > 0) line += $" · {s.Failures.Count:N0} title failures: " + string.Join(", ", s.Failures.Keys.OrderBy(x => x, StringComparer.Ordinal).Take(5)) + (s.Failures.Count > 5 ? ", …" : "");
        if (s.CheckedUtc > DateTime.MinValue) line += $" · {s.CheckedUtc.ToLocalTime():g}";
        return line;
    }

    private bool VerifySignature(byte[] manifest, string signature)
    {
        try
        {
            using var key = ECDsa.Create(); key.ImportFromPem(publicKeyPem);
            // Require P-256 exactly: key size and the named-curve OID 1.2.840.10045.3.1.7 (secp256r1 / nistP256).
            var oid = key.ExportParameters(false).Curve.Oid;
            var value = oid?.Value ?? (oid?.FriendlyName is { } friendly ? Oid.FromFriendlyName(friendly, OidGroup.All).Value : null);
            if (key.KeySize != 256 || value != "1.2.840.10045.3.1.7") return false;
            return key.VerifyData(manifest, Convert.FromBase64String(signature), HashAlgorithmName.SHA256, DSASignatureFormat.IeeeP1363FixedFieldConcatenation);
        }
        catch (Exception e) when (e is FormatException or CryptographicException or ArgumentException or PlatformNotSupportedException) { return false; }
    }

    // Advisory state only; see LoadCache. Title data and revisions are re-derived from the signed manifests.
    private async Task SaveStateAsync(Snapshot s, CancellationToken ct)
    {
        var failures = new JObject();
        foreach (var f in s.Failures.OrderBy(f => f.Key, StringComparer.Ordinal)) failures[f.Key] = new JObject { ["sha256"] = f.Value.Sha256, ["error"] = f.Value.Error };
        var state = new JObject { ["manifestRevision"] = s.ManifestRevision, ["checkedUtc"] = s.CheckedUtc, ["listed"] = new JArray(s.Listed.OrderBy(x => x, StringComparer.Ordinal)),
            ["statsListed"] = new JArray((s.StatsListed ?? []).OrderBy(x => x, StringComparer.Ordinal)), ["failures"] = failures };
        Directory.CreateDirectory(cacheDirectory);
        await WriteAtomicAsync(StatePath, new UTF8Encoding(false).GetBytes(state.ToString(Formatting.None)), ct).ConfigureAwait(false);
    }

    private void PruneTitleFiles(Snapshot s)
    {
        try
        {
            var keep = s.Cached.Values.Where(t => t.FileName != null).Select(t => t.FileName!).ToHashSet(StringComparer.OrdinalIgnoreCase);
            var manifests = s.Cached.Values.Where(t => t.Enabled).Select(t => t.FromManifest).Append(s.ManifestRevision).ToHashSet();
            if (Directory.Exists(ManifestFolder))
                foreach (var file in Directory.EnumerateFiles(ManifestFolder, "*.json"))
                    if (!int.TryParse(Path.GetFileNameWithoutExtension(file), out var rev) || !manifests.Contains(rev)) { File.Delete(file); if (File.Exists(file + ".sig")) File.Delete(file + ".sig"); }
            var folder = Path.Combine(cacheDirectory, "titles");
            if (Directory.Exists(folder))
                foreach (var file in Directory.EnumerateFiles(folder, "*.json")) if (!keep.Contains(Path.GetFileName(file))) File.Delete(file);
        }
        catch (IOException) { }
        catch (UnauthorizedAccessException) { }
    }

    private static async Task WriteAtomicAsync(string path, byte[] bytes, CancellationToken ct)
    {
        var temporary = path + "." + Guid.NewGuid().ToString("N") + ".tmp";
        try { await File.WriteAllBytesAsync(temporary, bytes, ct).ConfigureAwait(false); ct.ThrowIfCancellationRequested(); File.Move(temporary, path, true); }
        finally { if (File.Exists(temporary)) File.Delete(temporary); }
    }

    private static bool IsDataError(Exception e) => e is InvalidDataException or JsonException or System.Text.Json.JsonException or ArgumentException
        or InvalidCastException or FormatException or KeyNotFoundException or InvalidOperationException or OverflowException or DecoderFallbackException;

    private static JObject Parse(string text)
    {
        using var reader = new JsonTextReader(new StringReader(text)) { MaxDepth = 64, DateParseHandling = DateParseHandling.None };
        return JObject.Load(reader, new JsonLoadSettings { DuplicatePropertyNameHandling = DuplicatePropertyNameHandling.Error });
    }

    private static async Task<byte[]> ReadBytesAsync(HttpClient http, string uri, int limit, CancellationToken ct)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, uri);
        request.Headers.UserAgent.ParseAdd("AchievementLabs-CatalogClient/1.0");
        using var response = await http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, ct).ConfigureAwait(false);
        response.EnsureSuccessStatusCode();
        if (response.Content.Headers.ContentLength > limit) throw new InvalidDataException("Catalog download exceeds its size limit.");
        using var input = await response.Content.ReadAsStreamAsync(ct).ConfigureAwait(false);
        using var buffer = new MemoryStream(); var chunk = new byte[81920];
        while (true)
        {
            var count = await input.ReadAsync(chunk, ct).ConfigureAwait(false);
            if (count == 0) break;
            if (buffer.Length + count > limit) throw new InvalidDataException("Catalog download exceeds its size limit.");
            buffer.Write(chunk, 0, count);
        }
        return buffer.ToArray();
    }
}
