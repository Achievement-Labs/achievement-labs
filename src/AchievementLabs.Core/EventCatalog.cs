using System.Text.RegularExpressions;
using Newtonsoft.Json.Linq;
namespace AchievementLabs.Core;

public sealed class EventCatalog
{
    private static long sequence;
    private JObject? snapshot;
    private readonly Dictionary<string, string> templates = new();
    private readonly string directory;
    private readonly Func<string, CancellationToken, Task<string>>? templateReader;
    private EventCatalogStorage? storage;
    private EventCatalogStorage Storage => storage ??= new(directory);
    internal EventCatalog(JObject catalog, Func<string, CancellationToken, Task<string>> readTemplate)
    { directory = ""; snapshot = catalog; templateReader = readTemplate; }
    public EventCatalog(string directory) => this.directory = Path.GetFullPath(directory);
    internal EventCatalog(EventCatalogStorage storage) { this.storage = storage; directory = ""; }
    public Task<JObject> ReadAsync(CancellationToken cancellationToken = default) => templateReader != null ? Task.FromResult(snapshot!) : Storage.ReadAllAsync(cancellationToken);
    public Task<JObject> ReadIndexAsync(CancellationToken cancellationToken = default) { cancellationToken.ThrowIfCancellationRequested(); return Task.FromResult(templateReader != null ? snapshot! : Storage.Index); }
    public async Task<JObject> ReadTitleAsync(string titleId, CancellationToken cancellationToken = default) => templateReader != null
        ? snapshot![titleId] as JObject ?? throw new InvalidDataException("Unknown title ID.")
        : await Storage.ReadTitleAsync(titleId, cancellationToken);
    public async Task<IReadOnlyList<string>> BuildPayloadsAsync(string titleId, string achievementId, string xuid, DateTime timestamp, CancellationToken cancellationToken = default)
    {
        if (!Regex.IsMatch(titleId, @"^\d+$") || !Regex.IsMatch(achievementId, @"^\d+$")) throw new ArgumentException("Title and achievement IDs must be numeric.");
        var title = await ReadTitleAsync(titleId, cancellationToken);
        var entry = title["Achievements"]?[achievementId] as JObject ?? throw new InvalidOperationException("No event mapping is available for this achievement.");
        if (!templates.TryGetValue(titleId, out var template)) templates[titleId] = template = templateReader != null ? await templateReader(titleId, cancellationToken) : await Storage.ReadTemplateAsync(titleId, cancellationToken);
        var first = entry.Properties().FirstOrDefault()?.Value as JObject ?? throw new InvalidDataException("Empty event mapping.");
        var requests = first["ReplacementType"] != null ? new[] { entry } : entry.Properties().Select(p => (JObject)p.Value).ToArray();
        var bodies = new List<string>();
        var session = Guid.NewGuid().ToString();
        const int maxSends = 2000;
        var repeats = new List<int>(requests.Length);
        var sendCount = 0;
        var hasRepeat = false;
        foreach (var request in requests)
        {
            var repeatOps = request.Properties().Where(p => (string?)p.Value["ReplacementType"] == "Repeat").ToArray();
            if (repeatOps.Length > 1) throw new InvalidDataException("Only one Repeat operation is allowed per request.");
            var repeat = 1;
            if (repeatOps.Length == 1)
            {
                hasRepeat = true;
                var op = repeatOps[0].Value as JObject ?? throw new InvalidDataException("Invalid Repeat operation.");
                if (op.Count != 2 || op["Count"]?.Type != JTokenType.Integer || !int.TryParse(op["Count"]!.ToString(), out repeat) || repeat < 1 || repeat > maxSends)
                    throw new InvalidDataException("Repeat Count must be an integer from 1 to 2000.");
            }
            if (request.Count == repeatOps.Length) throw new InvalidDataException("A request needs a replacement operation.");
            sendCount += repeat;
            repeats.Add(repeat);
        }
        if (hasRepeat && sendCount > maxSends) throw new InvalidDataException("Event send count exceeds 2000.");
        long outputBytes = 0;
        var requestIndex = 0;
        foreach (var request in requests)
        {
            var repeat = repeats[requestIndex++];
            for (var iteration = 0; iteration < repeat; iteration++)
            {
                cancellationToken.ThrowIfCancellationRequested();
                var body = template;
                foreach (var property in request.Properties())
                {
                    var op = (JObject)property.Value;
                    var type = (string?)op["ReplacementType"];
                    if (type == "Repeat") continue;
                    string replacement = type switch
                    {
                        "Replace" or "RawBody" => op["Replacement"]?.ToString() ?? "",
                        "RangeInt" => Random.Shared.Next((int)op["Min"]!, (int)op["Max"]!).ToString(),
                        "RangeFloat" => ((float)Random.Shared.NextDouble() * ((float)op["Max"]! - (float)op["Min"]!) + (float)op["Min"]!).ToString(System.Globalization.CultureInfo.InvariantCulture),
                        "StupidFuckingLDAPTimestamp" => timestamp.ToFileTimeUtc().ToString(),
                        _ => throw new InvalidDataException("Unknown replacement operation: " + type)
                    };
                    body = type == "RawBody" ? replacement : body.Replace((string?)op["Target"] ?? throw new InvalidDataException("Missing replacement target."), replacement);
                }
                body = body.Replace("REPLACESEQ", Interlocked.Increment(ref sequence).ToString()).Replace("REPLACETIME", timestamp.ToUniversalTime().ToString("yyyy-MM-ddTHH:mm:ss.fffffffZ")).Replace("REPLACEXUID", xuid).Replace("REPLACESESSIONGUID", session);
                if (Regex.IsMatch(body, @"REPLACE[A-Z0-9_]+")) throw new InvalidDataException("The event mapping contains an unresolved placeholder.");
                var parsed = JObject.Parse(body);
                if (parsed["data"]?["baseData"]?["titleId"] is { } payloadTitle && payloadTitle.ToString() != titleId) throw new InvalidDataException("Event title ID does not match the selected title.");
                var result = parsed.ToString(Newtonsoft.Json.Formatting.None);
                outputBytes += System.Text.Encoding.UTF8.GetByteCount(result);
                if (hasRepeat && outputBytes > 64 * 1024 * 1024) throw new InvalidDataException("Event payload batch exceeds 64 MiB.");
                bodies.Add(result);
            }
        }
        return bodies;
    }
}
