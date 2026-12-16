using System.Text;
using System.Text.RegularExpressions;
using Newtonsoft.Json;
using Newtonsoft.Json.Linq;

namespace AchievementLabs.Core;

public sealed record EventUpdateSkip(string TitleId, string Name, string Reason);

/// <summary>
/// User-imported event packs in a separate validated cache. Official event data comes only from
/// <see cref="SignedEventCatalog"/>; this store never downloads anything.
/// </summary>
public sealed class UpstreamEventCatalogue
{
    public IReadOnlyList<EventUpdateSkip> SkippedEntries { get; private set; } = Array.Empty<EventUpdateSkip>();
    private readonly string cachePath;
    private readonly HashSet<string> reserved;
    private readonly HashSet<string> bundled;
    private readonly Func<string, JObject, string, bool>? matchesBundled;
    public string[] KnownTitleIds => Volatile.Read(ref current).Data.Properties().Where(p => EventCatalogStorage.ValidId(p.Name)).Select(p => p.Name).ToArray();
    private readonly SemaphoreSlim refreshGate = new(1, 1);
    private sealed record Snapshot(string Commit, DateTime CheckedUtc, JObject Data, Dictionary<string, string> Templates);
    private Snapshot current = new("", DateTime.MinValue, new JObject { ["SupportedTitleIDs"] = new JArray() }, new());
    public string Status { get; private set; } = "No custom event packs imported.";
    public string[] TitleIds => Volatile.Read(ref current).Templates.Keys.OrderBy(x => x, StringComparer.Ordinal).ToArray();

    public UpstreamEventCatalogue(string path, IEnumerable<string> reservedTitleIds, Func<string, JObject, string, bool>? matchesBundled = null, IEnumerable<string>? bundledTitleIds = null)
    {
        cachePath = path;
        this.matchesBundled = matchesBundled;
        bundled = (bundledTitleIds ?? []).ToHashSet(StringComparer.Ordinal);
        reserved = reservedTitleIds.ToHashSet(StringComparer.Ordinal);
        try
        {
            if (!File.Exists(path)) return;
            var info = new FileInfo(path);
            if (info.Length > 128 * 1024 * 1024) throw new InvalidDataException();
            var saved = Parse(File.ReadAllText(path));
            var commit = (string?)saved["commit"] ?? "";
            if (commit.Length > 0 && !Regex.IsMatch(commit, "^(?:[a-f0-9]{40}|[a-f0-9]{64})$")) throw new InvalidDataException();
            var data = saved["data"] as JObject ?? throw new InvalidDataException();
            var rawTemplates = saved["templates"] as JObject ?? throw new InvalidDataException();
            var templates = new Dictionary<string, string>();
            var safe = new JObject();
            foreach (var entry in data.Properties().Where(p => p.Name != "SupportedTitleIDs"))
            {
                if (reserved.Contains(entry.Name)) continue;
                if (!EventCatalogStorage.ValidId(entry.Name)) throw new InvalidDataException("Invalid cached title identity.");
                var block = data[entry.Name] as JObject ?? throw new InvalidDataException();
                EventCatalogSchema.ValidateTitle(block);
                if ((bool?)block["Enabled"] == false) { safe[entry.Name] = DisabledBlock(); continue; }
                var template = rawTemplates[entry.Name]?.Type == JTokenType.String ? rawTemplates[entry.Name]!.ToString() : throw new InvalidDataException();
                ValidateAsync(entry.Name, block, template, CancellationToken.None).GetAwaiter().GetResult();
                safe[entry.Name] = block.DeepClone(); templates.Add(entry.Name, template);
            }
            safe["SupportedTitleIDs"] = new JArray(templates.Keys);
            current = new(commit, (DateTime?)saved["checkedUtc"] ?? DateTime.MinValue, safe, templates);
            Status = $"Loaded {templates.Count:N0} imported custom titles.";
        }
        catch { Status = "Imported event pack cache could not be validated; it was ignored."; }
    }

    public Dictionary<string, LibraryEventSupport> LibrarySupport()
    {
        var snapshot = Volatile.Read(ref current);
        return snapshot.Data.Properties().Where(p => EventCatalogStorage.ValidId(p.Name) && p.Value is JObject)
            .ToDictionary(p => p.Name, p => new LibraryEventSupport(snapshot.Templates.ContainsKey(p.Name),
                (bool?)p.Value["FullySupported"] == true, (p.Value["Achievements"] as JObject)?.Count ?? 0,
                PartiallySupported: (bool?)p.Value["PartiallySupported"] == true));
    }
    public bool Contains(string titleId) => Volatile.Read(ref current).Templates.ContainsKey(titleId);
    public string? Fingerprint(string titleId, string achievementId)
    {
        var state = Volatile.Read(ref current);
        return EventCheckpoint.Fingerprint(state.Data[titleId]?["Achievements"]?[achievementId], state.Templates.GetValueOrDefault(titleId));
    }
    public async Task<int> ImportPackAsync(string text, CancellationToken ct = default)
    {
        if (Encoding.UTF8.GetByteCount(text) > 64 * 1024 * 1024) throw new InvalidDataException("Event pack exceeds 64 MB.");
        var pack = Parse(text);
        if ((int?)pack["schemaVersion"] is not (1 or 2) || pack["titles"] is not JObject titles || titles.Count > 5000)
            throw new InvalidDataException("Choose an event pack containing templates and achievement mappings, not a single game template.");
        await refreshGate.WaitAsync(ct).ConfigureAwait(false);
        try
        {
            var previous = Volatile.Read(ref current);
            var data = (JObject)previous.Data.DeepClone();
            var templates = new Dictionary<string, string>(previous.Templates, StringComparer.Ordinal);
            int added = 0;
            var skippedEntries = new List<EventUpdateSkip>();
            foreach (var title in titles.Properties())
            {
                ct.ThrowIfCancellationRequested();
                if (!Regex.IsMatch(title.Name, "^[0-9]{1,10}$") || title.Value is not JObject) throw new InvalidDataException("Invalid event title.");
                bool legacyPack = (int?)pack["schemaVersion"] == 1;
                if (reserved.Contains(title.Name) || legacyPack && (bundled.Contains(title.Name) || data[title.Name] != null))
                {
                    skippedEntries.Add(new(title.Name, (string?)title.Value["name"] ?? "", reserved.Contains(title.Name)
                        ? "Protected mapping or title already owned by the bundled/official catalogue."
                        : "Legacy pack cannot replace an existing title. Use a schema 2 pack."));
                    continue;
                }
                var status = title.Value["status"] as JObject;
                var classification = (string?)status?["classification"];
                if (classification == "Unsupported")
                {
                    if ((int?)status?["count"] != 0 || title.Value["recipes"]?["recipes"] is not JObject { Count: 0 }
                        || (string?)title.Value["template"] != "" || status?["reason"]?.Type != JTokenType.String)
                        throw new InvalidDataException("Invalid disabled event record.");
                    var disabled = DisabledBlock();
                    if (!JToken.DeepEquals(data[title.Name], disabled)) added++;
                    data.Remove("SupportedTitleIDs"); data[title.Name] = disabled; templates.Remove(title.Name); continue;
                }
                var template = (string?)title.Value["template"] ?? throw new InvalidDataException("Missing event template.");
                var recipes = title.Value["recipes"]?["recipes"] as JObject ?? throw new InvalidDataException("Missing achievement mappings.");
                if (status != null && (classification is not ("Supported" or "Testing") || (int?)status["count"] != recipes.Count
                    || status["reason"] is { Type: not JTokenType.Null })) throw new InvalidDataException("Invalid event support metadata.");
                if (!legacyPack && status == null) throw new InvalidDataException("Missing event support metadata.");
                var achievements = new JObject();
                foreach (var recipe in recipes.Properties())
                {
                    if (!Regex.IsMatch(recipe.Name, "^[0-9]{1,10}$") || recipe.Value is not JArray requests || requests.Count is < 1 or > 1000) throw new InvalidDataException("Invalid achievement mapping.");
                    var converted = new JObject(); int r = 0;
                    foreach (var request in requests)
                    {
                        if (request is not JArray operations || operations.Count is < 1 or > 100) throw new InvalidDataException("Invalid replacement list.");
                        var mapped = new JObject(); int n = 0;
                        foreach (var op in operations)
                        {
                            if (op["target"]?.Type != JTokenType.String || op["value"]?.Type != JTokenType.String) throw new InvalidDataException("Invalid replacement.");
                            mapped[(n++).ToString()] = new JObject { ["ReplacementType"] = "Replace", ["Target"] = op["target"]!.DeepClone(), ["Replacement"] = op["value"]!.DeepClone() };
                        }
                        converted["Request" + ++r] = mapped;
                    }
                    achievements[recipe.Name] = converted;
                }
                var block = new JObject { ["Enabled"] = true, ["FullySupported"] = classification == "Supported", ["Achievements"] = achievements };
                await ValidateAsync(title.Name, block, template, ct).ConfigureAwait(false);
                if (JToken.DeepEquals(data[title.Name], block) && templates.GetValueOrDefault(title.Name) == template) continue;
                data.Remove("SupportedTitleIDs");
                if (matchesBundled?.Invoke(title.Name, block, template) == true) { data.Remove(title.Name); templates.Remove(title.Name); }
                else { data[title.Name] = block.DeepClone(); templates[title.Name] = template; }
                added++;
            }
            data.Remove("SupportedTitleIDs"); data["SupportedTitleIDs"] = new JArray(templates.Keys);
            var next = new Snapshot(previous.Commit, previous.CheckedUtc, data, templates);
            var saved = new JObject { ["commit"] = next.Commit, ["checkedUtc"] = next.CheckedUtc, ["data"] = data, ["templates"] = JObject.FromObject(templates) };
            Directory.CreateDirectory(Path.GetDirectoryName(Path.GetFullPath(cachePath))!);
            var temporary = cachePath + "." + Guid.NewGuid().ToString("N") + ".tmp";
            try { await WriteCacheAsync(temporary, saved, ct).ConfigureAwait(false); ct.ThrowIfCancellationRequested(); File.Move(temporary, cachePath, true); }
            finally { if (File.Exists(temporary)) File.Delete(temporary); }
            Volatile.Write(ref current, next);
            SkippedEntries = skippedEntries.ToArray();
            Status = $"Imported {added:N0} event updates · {skippedEntries.Count:N0} entries skipped. Open skipped-entry details for the reasons.";
            return added;
        }
        finally { refreshGate.Release(); }
    }
    private static JObject DisabledBlock() => new() { ["Enabled"] = false, ["FullySupported"] = false, ["Achievements"] = new JObject() };
    public EventTitleMapping Title(string titleId)
    {
        var state = Volatile.Read(ref current);
        return new(((JObject)state.Data[titleId]!["Achievements"]!).Properties().Select(p => p.Name).ToArray());
    }
    public async Task<EventPayloads> PayloadsAsync(string titleId, string achievementId, string xuid, CancellationToken ct)
    {
        var state = Volatile.Read(ref current);
        var catalogue = new EventCatalog(state.Data, (id, token) => { token.ThrowIfCancellationRequested(); return Task.FromResult(state.Templates[id]); });
        return new((await catalogue.BuildPayloadsAsync(titleId, achievementId, xuid, DateTime.UtcNow, ct).ConfigureAwait(false)).ToArray());
    }

    private static async Task WriteCacheAsync(string path, JObject saved, CancellationToken ct)
    {
        var text = saved.ToString(Formatting.None);
        if (Encoding.UTF8.GetByteCount(text) > 128L * 1024 * 1024) throw new InvalidDataException("Validated cache size limit exceeded.");
        await File.WriteAllTextAsync(path, text, ct).ConfigureAwait(false);
    }
    private static JObject Parse(string text)
    {
        using var reader = new JsonTextReader(new StringReader(text)) { MaxDepth = 64, DateParseHandling = DateParseHandling.None };
        return JObject.Load(reader, new JsonLoadSettings { DuplicatePropertyNameHandling = DuplicatePropertyNameHandling.Error });
    }
    internal static async Task ValidateAsync(string id, JObject block, string template, CancellationToken ct, bool officialCatalog = false)
    {
        if (!Regex.IsMatch(id, "^[0-9]{1,10}$") || template.Length > 1024 * 1024 || block["Achievements"] is not JObject achievements || (!officialCatalog && achievements.Count == 0) || achievements.Count > 2000) throw new InvalidDataException();
        EventCatalogSchema.ValidateTitle(block);
        var catalog = new EventCatalog(new JObject { [id] = block.DeepClone(), ["SupportedTitleIDs"] = new JArray(id) }, (_, _) => Task.FromResult(template));
        if (officialCatalog)
        {
            foreach (var achievement in achievements.Properties())
            {
                var rendered = await catalog.BuildPayloadsAsync(id, achievement.Name, "0", DateTime.UnixEpoch, ct).ConfigureAwait(false);
                if (rendered.Count == 0 || rendered.Any(body => body.Length > 2 * 1024 * 1024))
                    throw new InvalidDataException("Invalid official event payload count or size.");
            }
            return;
        }
        foreach (var achievement in achievements.Properties())
        {
            // Auto-import only ordinary deterministic replacements; unsupported schemas need review.
            var ops = (achievement.Value as JObject ?? throw new InvalidDataException()).DescendantsAndSelf().OfType<JObject>().Where(o => o["ReplacementType"] != null).ToArray();
            if (ops.Length == 0 || ops.Length > 100000 || ops.Any(o => (string?)o["ReplacementType"] switch {
                "Replace" => string.IsNullOrEmpty((string?)o["Target"]) || o["Replacement"]?.Type != JTokenType.String,
                "Repeat" => o.Count != 2 || o["Count"]?.Type != JTokenType.Integer || !int.TryParse(o["Count"]!.ToString(), out var count) || count < 1 || count > 2000,
                _ => true
            })) throw new InvalidDataException();
            var mapping = (JObject)achievement.Value;
            var first = mapping.Properties().First().Value as JObject ?? throw new InvalidDataException();
            var requests = first["ReplacementType"] != null ? new[]{mapping} : mapping.Properties().Select(p => (JObject)p.Value).ToArray();
            var sendCount = 0;
            var hasRepeat = false;
            foreach (var request in requests) {
                var repeat = request.Properties().Where(p => (string?)p.Value["ReplacementType"] == "Repeat").ToArray();
                if (repeat.Length > 1 || request.Count == repeat.Length) throw new InvalidDataException("Invalid Repeat operation.");
                hasRepeat |= repeat.Length != 0;
                sendCount += repeat.Length == 0 ? 1 : (int)repeat[0].Value["Count"]!;
                var draft = template;
                foreach (var operation in request.Properties()) {
                    var op = (JObject)operation.Value;
                    if ((string?)op["ReplacementType"] == "Repeat") continue;
                    var target = (string)op["Target"]!;
                    if (!draft.Contains(target, StringComparison.Ordinal)) throw new InvalidDataException("Replacement target is absent.");
                    var replacement = (string)op["Replacement"]!;
                    var occurrences = (draft.Length - draft.Replace(target, "", StringComparison.Ordinal).Length) / target.Length;
                    if (replacement.Length > 1024 * 1024 || (long)draft.Length + (long)occurrences * (replacement.Length - target.Length) > 2 * 1024 * 1024) throw new InvalidDataException("Event expansion limit exceeded.");
                    draft = draft.Replace(target, (string)op["Replacement"]!, StringComparison.Ordinal);
                }
            }
            if (hasRepeat && sendCount > 2000) throw new InvalidDataException("Event send limit exceeded.");
            var bodies = await catalog.BuildPayloadsAsync(id, achievement.Name, "0", DateTime.UnixEpoch, ct).ConfigureAwait(false);
            if (bodies.Count == 0 || bodies.Count > (hasRepeat ? 2000 : 1000)) throw new InvalidDataException();
            foreach (var text in bodies)
            {
                using var strict = System.Text.Json.JsonDocument.Parse(text);
                var body = JObject.Parse(text)["data"]?["baseData"];
                if (body?["titleId"]?.ToString() != id || !Guid.TryParse((string?)body["serviceConfigId"], out _) || string.IsNullOrEmpty((string?)body["name"])) throw new InvalidDataException();
                if (JObject.Parse(text)["name"] is not JValue name || name.Type != JTokenType.String || !name.ToString().StartsWith("Microsoft.XboxLive.T" + id + ".", StringComparison.Ordinal)) throw new InvalidDataException();
            }
        }
    }
}
