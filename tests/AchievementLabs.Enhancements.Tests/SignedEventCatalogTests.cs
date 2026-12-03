using System.Net;
using System.Security.Cryptography;
using System.Text;
using AchievementLabs.Core;
using Newtonsoft.Json.Linq;

public static class SignedEventCatalogTests
{
    static void Assert(bool value, string message) { if (!value) throw new Exception(message); }
    const string Base = "https://achievement-labs.github.io/achievement-labs-catalog/v1/";

    internal sealed class Server : HttpMessageHandler
    {
        public readonly Dictionary<string, byte[]> Files = new();
        public bool Offline;
        public int TitleDownloads, ReleaseCalls;
        public TaskCompletionSource? TitleGate;
        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            var url = request.RequestUri!.AbsoluteUri;
            // The retired release-zip source talked to GitHub; count any such call so tests can prove it never happens.
            if (url.StartsWith("https://api.github.com/repos/Achievement-Labs/achievement-labs/", StringComparison.Ordinal)) { ReleaseCalls++; return new HttpResponseMessage(HttpStatusCode.Forbidden); }
            Assert(url.StartsWith(Base, StringComparison.Ordinal), "Only the catalog endpoint is contacted: " + url);
            Assert(request.Method == HttpMethod.Get && !request.Headers.Contains("Authorization"), "Public read only; no tokens");
            if (Offline) throw new HttpRequestException("offline");
            if (url.Contains("/titles/", StringComparison.Ordinal)) { TitleDownloads++; if (TitleGate is { } gate) await gate.Task.WaitAsync(ct); }
            return Files.TryGetValue(url, out var bytes) ? new HttpResponseMessage(HttpStatusCode.OK) { Content = new ByteArrayContent(bytes) } : new HttpResponseMessage(HttpStatusCode.NotFound);
        }
    }

    // Two requests for achievement 1, so a checkpoint can sit between them.
    static JObject TwoRequestBlock(string value) => JObject.Parse("{\"Enabled\":true,\"FullySupported\":true,\"Achievements\":{\"1\":{\"Request1\":{\"0\":{\"ReplacementType\":\"Replace\",\"Target\":\"REPLACEACH\",\"Replacement\":\"" + value + "\"}},\"Request2\":{\"0\":{\"ReplacementType\":\"Replace\",\"Target\":\"REPLACEACH\",\"Replacement\":\"" + value + "b\"}}}}}");
    static byte[] TwoRequestBundle(string id, int revision, string value) => Encoding.UTF8.GetBytes(new JObject
    { ["titleId"] = id, ["revision"] = revision, ["data"] = TwoRequestBlock(value), ["template"] = Template(id), ["stats"] = null }.ToString());
    static string ClientAchievement(EventCatalogClient client, string id, int request = 0) =>
        JObject.Parse(client.GetPayloadsAsync(id, "1", "0", default).GetAwaiter().GetResult().Payloads[request])["data"]!["baseData"]!["properties"]!["AchievementID"]!.ToString();
    static JObject Block(string value) => JObject.Parse("{\"Enabled\":true,\"FullySupported\":true,\"Achievements\":{\"1\":{\"Id\":{\"ReplacementType\":\"Replace\",\"Target\":\"REPLACEACH\",\"Replacement\":\"" + value + "\"}}}}");
    internal static string Template(string id) => new JObject { ["name"] = "Microsoft.XboxLive.T" + id + ".AchievementUnlock", ["data"] = new JObject { ["baseData"] = new JObject { ["titleId"] = id, ["serviceConfigId"] = "11111111-2222-3333-4444-555555555555", ["name"] = "AchievementUnlock", ["userId"] = "REPLACEXUID", ["properties"] = new JObject { ["AchievementID"] = "REPLACEACH" } } } }.ToString();
    static byte[] Bundle(string id, int revision, string value, string? templateId = null) => Encoding.UTF8.GetBytes(new JObject
    { ["titleId"] = id, ["revision"] = revision, ["data"] = Block(value), ["template"] = Template(templateId ?? id), ["stats"] = null }.ToString());

    /// <summary>Builds a catalog: (id, revision, bundle bytes or null for disabled). Returns manifest bytes and title files by relative path.</summary>
    internal static (byte[] Manifest, Dictionary<string, byte[]> Titles) Catalog(int revision, params (string Id, int Revision, byte[]? Bytes)[] titles) => Catalog(revision, titles, []);
    /// <summary>As <see cref="Catalog(int, (string, int, byte[]?)[])"/> plus the optional statsTitles map (stat-only bundles).</summary>
    internal static (byte[] Manifest, Dictionary<string, byte[]> Titles) Catalog(int revision, (string Id, int Revision, byte[]? Bytes)[] titles, (string Id, int Revision, byte[] Bytes)[] statsTitles)
    {
        var entries = new JObject(); var files = new Dictionary<string, byte[]>(); var stats = new JObject();
        foreach (var (id, rev, bytes) in statsTitles)
        {
            var sha = Convert.ToHexString(SHA256.HashData(bytes)).ToLowerInvariant();
            var path = "titles/" + id + "." + sha[..12] + ".json"; files[path] = bytes;
            stats[id] = new JObject { ["revision"] = rev, ["name"] = "S" + id, ["sha256"] = sha, ["size"] = bytes.Length, ["path"] = path };
        }
        foreach (var (id, rev, bytes) in titles)
        {
            if (bytes == null) { entries[id] = new JObject { ["revision"] = rev, ["enabled"] = false, ["name"] = "T" + id, ["fullySupported"] = false, ["partiallySupported"] = false, ["achievements"] = 0 }; continue; }
            var sha = Convert.ToHexString(SHA256.HashData(bytes)).ToLowerInvariant();
            var path = "titles/" + id + "." + sha[..12] + ".json"; files[path] = bytes;
            entries[id] = new JObject { ["revision"] = rev, ["sha256"] = sha, ["size"] = bytes.Length, ["path"] = path, ["name"] = "T" + id, ["enabled"] = true, ["fullySupported"] = true, ["partiallySupported"] = false, ["achievements"] = 1 };
        }
        var manifest = new JObject { ["schema"] = 1, ["revision"] = revision, ["commit"] = new string('a', 40), ["generatedUtc"] = "2026-11-23T00:00:00Z", ["titles"] = entries };
        if (stats.Count > 0) manifest["statsTitles"] = stats;
        return (Encoding.UTF8.GetBytes(manifest.ToString()), files);
    }
    internal static void Publish(Server server, ECDsa key, (byte[] Manifest, Dictionary<string, byte[]> Titles) catalog, byte[]? signatureOverride = null)
    {
        server.Files.Clear();
        server.Files[Base + "manifest.json"] = catalog.Manifest;
        server.Files[Base + "manifest.json.sig"] = Encoding.ASCII.GetBytes(Convert.ToBase64String(signatureOverride
            ?? key.SignData(catalog.Manifest, HashAlgorithmName.SHA256, DSASignatureFormat.IeeeP1363FixedFieldConcatenation)));
        foreach (var file in catalog.Titles) server.Files[Base + file.Key] = file.Value;
    }
    static string Achievement(SignedEventCatalog catalog, string id) =>
        JObject.Parse(catalog.PayloadsAsync(id, "1", "0", default).GetAwaiter().GetResult().Payloads[0])["data"]!["baseData"]!["properties"]!["AchievementID"]!.ToString();
    static CatalogRefreshOutcome RefreshAndLoad(SignedEventCatalog catalog, HttpClient http, Server server, bool force = true, bool startup = false)
    {
        var outcome = catalog.RefreshAsync(http, force, default, startup).GetAwaiter().GetResult();
        if (outcome is not (CatalogRefreshOutcome.Applied or CatalogRefreshOutcome.Unchanged)) return outcome;
        var manifest = JObject.Parse(Encoding.UTF8.GetString(server.Files[Base + "manifest.json"]));
        foreach (var title in ((JObject)manifest["titles"]!).Properties().Where(p => (bool?)p.Value["enabled"] == true))
            try { catalog.PayloadsAsync(title.Name, "1", "0", default).GetAwaiter().GetResult(); } catch (InvalidOperationException) { }
        foreach (var title in (manifest["statsTitles"] as JObject ?? new JObject()).Properties())
            try { catalog.StatDataAsync(title.Name).GetAwaiter().GetResult(); } catch (InvalidOperationException) { }
        return outcome;
    }
    public static void Run()
    {
        var dir = Path.Combine(Path.GetTempPath(), "labs-signed-catalog-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(dir);
        try
        {
            using var key = ECDsa.Create(ECCurve.NamedCurves.nistP256);
            var pem = key.ExportSubjectPublicKeyInfoPem();
            var server = new Server(); using var http = new HttpClient(server);
            var cache = Path.Combine(dir, "cache");
            SignedEventCatalog Open() => new(cache, ["345903534"], pem, downloadHttp: http);

            // Initial accept: three good titles and one disabled title.
            var v1 = Catalog(10, ("101", 1, Bundle("101", 1, "1")), ("102", 1, Bundle("102", 1, "1")), ("103", 1, Bundle("103", 1, "1")), ("104", 1, null));
            Publish(server, key, v1);
            var catalog = Open();
            Assert(catalog.KnownTitleIds.Length == 0 && catalog.LibrarySupport().Count == 0 && catalog.AcceptedRevision == 0, "No event data before the signed catalog (or its cache) loads");
            Assert(catalog.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Applied && server.TitleDownloads == 0
                && catalog.LibrarySupport().Count == 4, "Initial refresh loads only the signed manifest: " + catalog.Status);
            Assert(Achievement(catalog, "101") == "1" && server.TitleDownloads == 1, "Opening one title downloads only its verified bundle");
            Assert(RefreshAndLoad(catalog, http, server) == CatalogRefreshOutcome.Unchanged && server.TitleDownloads == 3, "Remaining titles load on demand");
            Assert(Achievement(catalog, "101") == "1" && !catalog.LibrarySupport()["104"].Available && catalog.AcceptedRevision == 10, "Accepted titles serve payloads; disabled titles are unavailable");
            Assert(catalog.LibrarySupport()["101"] is { CatalogRevision: 1, CatalogSource: "catalog", CatalogError: null }, "Per-title revision and source are exposed");
            var statePath = Path.Combine(cache, "state.json");
            Assert(File.Exists(statePath) && !Directory.EnumerateFiles(cache, "*.tmp", SearchOption.AllDirectories).Any(), "Cache is written atomically");

            // Unchanged manifest: no title downloads.
            var downloads = server.TitleDownloads;
            Assert(catalog.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Unchanged && server.TitleDownloads == downloads, "Unchanged manifest causes no downloads");
            Assert(catalog.RefreshAsync(http).GetAwaiter().GetResult() == CatalogRefreshOutcome.Throttled, "Hourly throttle applies to unforced checks");

            // A previously accepted manifest does not mean every title file is present. Repair the selected file
            // after a restart even when the manifest bytes and advisory failure list are unchanged.
            var missing102 = v1.Titles.Keys.Single(k => k.StartsWith("titles/102.", StringComparison.Ordinal));
            File.Delete(Path.Combine(cache, missing102.Replace('/', Path.DirectorySeparatorChar)));
            var repaired = Open();
            var beforeRepair = server.TitleDownloads;
            Assert(repaired.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Unchanged
                && server.TitleDownloads == beforeRepair, "Manifest refresh never downloads missing title files");
            Assert(Achievement(repaired, "102") == "1" && server.TitleDownloads == beforeRepair + 1,
                "Selecting a title repairs its missing verified cache file");

            // One bad title among good ones: 102 renders with the wrong title id; 101 and 103 still update; 102 keeps its last good version.
            var v2 = Catalog(11, ("101", 2, Bundle("101", 2, "2")), ("102", 2, Bundle("102", 2, "2", templateId: "999")), ("103", 2, Bundle("103", 2, "2")), ("104", 1, null));
            Publish(server, key, v2);
            Assert(RefreshAndLoad(catalog, http, server) == CatalogRefreshOutcome.Applied, "Partial update applies");
            Assert(Achievement(catalog, "101") == "2" && Achievement(catalog, "103") == "2" && Achievement(catalog, "102") == "1", "Bad title keeps its previous good version while others apply");
            Assert(catalog.LastError("102") != null && catalog.LastError("101") == null && catalog.Status.Contains("1 title failures: 102"), "Per-title failure recorded and shown: " + catalog.Status);
            Assert(Achievement(Open(), "102") == "1" && Open().LastError("102") != null, "Last good version and failure survive restart");

            // sha mismatch: the served file differs from the manifest digest.
            var v3 = Catalog(12, ("101", 3, Bundle("101", 3, "3")), ("102", 2, Bundle("102", 2, "2", templateId: "999")), ("103", 3, Bundle("103", 3, "3")), ("104", 1, null));
            var tampered = v3.Titles.Keys.Single(k => k.StartsWith("titles/103.", StringComparison.Ordinal));
            var forged = Bundle("103", 3, "9"); v3.Titles[tampered] = forged;
            Publish(server, key, v3);
            RefreshAndLoad(catalog, http, server);
            Assert(Achievement(catalog, "101") == "3" && Achievement(catalog, "103") == "2" && catalog.LastError("103") is { } shaError && (shaError.Contains("sha256") || shaError.Contains("size")), "sha/size mismatch rejects only that title");

            // Bad signature: nothing changes on disk or in memory.
            var before = File.ReadAllBytes(statePath);
            var v4 = Catalog(13, ("101", 4, Bundle("101", 4, "4")));
            Publish(server, key, v4, signatureOverride: new byte[64]);
            Assert(catalog.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Rejected && catalog.Status.Contains("signature"), "Bad signature rejected");
            Assert(File.ReadAllBytes(statePath).SequenceEqual(before) && Achievement(catalog, "101") == "3" && catalog.AcceptedRevision == 12, "Bad signature cannot wipe data");
            using (var other = ECDsa.Create(ECCurve.NamedCurves.nistP256))
            {
                Publish(server, other, v4);
                Assert(catalog.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Rejected, "Manifest signed by another key rejected");
            }

            // Lower manifest revision (validly signed): rollback rejected.
            var old = Catalog(5, ("101", 1, Bundle("101", 1, "1")));
            Publish(server, key, old);
            Assert(catalog.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Rejected && catalog.Status.Contains("older"), "Lower manifest revision rejected");
            Assert(File.ReadAllBytes(statePath).SequenceEqual(before) && Achievement(catalog, "101") == "3", "Rollback cannot wipe data");

            // Unreachable / unconfigured key: report Unreachable and keep the verified data; there is no other source.
            server.Offline = true;
            Assert(catalog.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Unreachable && Achievement(catalog, "101") == "3", "Unreachable catalog keeps verified data");
            server.Offline = false; Publish(server, key, v3);
            Assert(new SignedEventCatalog(cache, [], SignedEventCatalog.PlaceholderKeyPem).RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Unreachable
                && SignedEventCatalog.IsPlaceholderKey(SignedEventCatalog.PlaceholderKeyPem), "Placeholder signing key never trusts unsigned data");
            Assert(!SignedEventCatalog.IsPlaceholderKey(SignedEventCatalog.PublicKeyPem), "Shipped catalog key is a real key, not the placeholder");
            using (var shipped = System.Security.Cryptography.ECDsa.Create()) {
                shipped.ImportFromPem(SignedEventCatalog.PublicKeyPem);
                Assert(shipped.KeySize == 256 && shipped.ExportParameters(false).Curve.Oid.Value == "1.2.840.10045.3.1.7", "Shipped catalog key is P-256");
            }

            // Refresh while a queue is active: in-flight payload builds use the old snapshot until the atomic swap.
            var queueCache = Path.Combine(dir, "queue");
            var queued = new SignedEventCatalog(queueCache, [], pem, downloadHttp: http);
            Publish(server, key, Catalog(1, ("201", 1, Bundle("201", 1, "1"))));
            RefreshAndLoad(queued, http, server);
            Publish(server, key, Catalog(2, ("201", 2, Bundle("201", 2, "2"))));
            server.TitleGate = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            Assert(queued.RefreshAsync(http, false, default, startup: true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Applied,
                "Manifest refresh completes without downloading a title");
            var refresh = Task.Run(() => Achievement(queued, "201"));
            Assert(!refresh.Wait(100), "Selected title waits for its bundle without blocking manifest refresh");
            server.TitleGate.SetResult();
            Assert(refresh.GetAwaiter().GetResult() == "2", "Next achievement uses the new verified bundle");
            server.TitleGate = null;

            // A title dropped from a later accepted manifest stays disabled.
            Publish(server, key, Catalog(22, ("105", 1, Bundle("105", 1, "1"))));
            RefreshAndLoad(catalog, http, server);
            Assert(!catalog.LibrarySupport()["101"].Available && catalog.LibrarySupport()["101"].CatalogSource == "catalog", "Removed title is disabled");
            bool removedBlocked = false;
            try { catalog.PayloadsAsync("101", "1", "0", default).GetAwaiter().GetResult(); } catch (InvalidOperationException) { removedBlocked = true; }
            Assert(removedBlocked && !Open().LibrarySupport()["101"].Available, "Removed title stays off after restart");
            Publish(server, key, Catalog(23, ("101", 8, Bundle("101", 8, "8")), ("105", 1, Bundle("105", 1, "1"))));
            RefreshAndLoad(catalog, http, server);
            Assert(Achievement(catalog, "101") == "8", "Re-published title becomes available again");

            // Review fixes ---------------------------------------------------------------------------------------

            // A title that never downloaded successfully (so was never cached) and is then dropped must stay
            // unavailable, including after restart.
            var tombCache = Path.Combine(dir, "tomb");
            var tomb = new SignedEventCatalog(tombCache, [], pem, downloadHttp: http);
            var tombV1 = Catalog(30, ("401", 5, Bundle("401", 5, "5")), ("402", 5, Bundle("402", 5, "5")));
            tombV1.Titles[tombV1.Titles.Keys.Single(k => k.StartsWith("titles/401.", StringComparison.Ordinal))] = Bundle("401", 5, "forged");
            Publish(server, key, tombV1);
            RefreshAndLoad(tomb, http, server);
            Assert(tomb.LastError("401") != null && tomb.LibrarySupport()["401"].CatalogError != null && Achievement(tomb, "402") == "5", "A failed title is reported while others load");
            Publish(server, key, Catalog(31, ("402", 5, Bundle("402", 5, "5"))));
            RefreshAndLoad(tomb, http, server);
            Assert(!tomb.LibrarySupport()["401"].Available && tomb.LibrarySupport()["402"].Available, "Never-cached title dropped by the catalog is unavailable");
            Assert(!new SignedEventCatalog(tombCache, [], pem).LibrarySupport()["401"].Available, "Dropped never-cached title stays off after restart");

            // state.json is not authoritative: a corrupted floor is ignored and real manifests are still accepted.
            var floorCache = Path.Combine(dir, "floor");
            Publish(server, key, Catalog(5, ("301", 5, Bundle("301", 5, "5"))));
            RefreshAndLoad(new SignedEventCatalog(floorCache, [], pem, downloadHttp: http), http, server);
            var floorState = Path.Combine(floorCache, "state.json");
            var tamperedState = JObject.Parse(File.ReadAllText(floorState)); tamperedState["manifestRevision"] = 2147483647; File.WriteAllText(floorState, tamperedState.ToString());
            var floorCatalog = new SignedEventCatalog(floorCache, [], pem, downloadHttp: http);
            Assert(floorCatalog.AcceptedRevision == 5 && Achievement(floorCatalog, "301") == "5", "Floor and titles come from the verified cached manifest, not state.json");
            Publish(server, key, Catalog(6, ("301", 6, Bundle("301", 6, "6"))));
            Assert(floorCatalog.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Applied && Achievement(floorCatalog, "301") == "6", "Real newer manifest accepted despite a corrupted state floor");
            // A cached manifest whose signature no longer verifies discards the cache: floor 0 and no event data until a refresh.
            File.WriteAllText(Path.Combine(floorCache, "manifests", "6.json.sig"), Convert.ToBase64String(new byte[64]));
            var discarded = new SignedEventCatalog(floorCache, [], pem, downloadHttp: http);
            Assert(discarded.AcceptedRevision == 0 && !discarded.LibrarySupport().ContainsKey("301"), "Unverifiable cache is discarded; nothing unsigned is served");

            // Title revision above its manifest revision breaks the shared scale and is rejected.
            Publish(server, key, Catalog(7, ("301", 8, Bundle("301", 8, "8"))));
            Assert(discarded.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Rejected && discarded.Status.Contains("above manifest revision"), "Title revision above manifest revision rejected");

            // Only P-256 keys verify (curve OID 1.2.840.10045.3.1.7), even with a valid signature from another curve.
            using (var p384 = ECDsa.Create(ECCurve.NamedCurves.nistP384))
            {
                var other = new SignedEventCatalog(Path.Combine(dir, "p384"), [], p384.ExportSubjectPublicKeyInfoPem());
                Publish(server, p384, Catalog(9, ("301", 9, Bundle("301", 9, "9"))));
                Assert(other.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Rejected, "Non-P-256 key rejected");
            }

            // Stat-only titles ("data": null + stats object + non-empty template): served to the Stats editor only.
            static byte[] StatOnly(string id, int revision, JToken? stats, string? template) { var b = new JObject { ["titleId"] = id, ["revision"] = revision, ["data"] = null, ["stats"] = stats };
                if (template != null) b["template"] = template; return Encoding.UTF8.GetBytes(b.ToString()); }
            var statStats = JObject.Parse("{\"Stats\":{\"S\":{\"Type\":\"Integer\"}},\"StatsMode\":\"Event\"}");
            var statCache = Path.Combine(dir, "statonly");
            var statCatalog = new SignedEventCatalog(statCache, [], pem, downloadHttp: http);
            // statsTitles: 601 good; 602 null stats, 603 no template, 605 blank template, 606 an event bundle. titles: 607 a stat-only bundle.
            Publish(server, key, Catalog(70, [("604", 70, Bundle("604", 70, "e")), ("607", 70, StatOnly("607", 70, statStats, Template("607")))],
                [("601", 70, StatOnly("601", 70, statStats, Template("601"))), ("602", 70, StatOnly("602", 70, null, Template("602"))),
                 ("603", 70, StatOnly("603", 70, statStats, null)), ("605", 70, StatOnly("605", 70, statStats, "  ")), ("606", 70, Bundle("606", 70, "x"))]));
            Assert(RefreshAndLoad(statCatalog, http, server) == CatalogRefreshOutcome.Applied, "Catalog with stat-only titles applies");
            Assert(statCatalog.StatData("601") is { } so && JToken.DeepEquals(so.Stats, statStats) && so.Template == Template("601"), "Stat-only bundle accepted and serves stats/template");
            Assert(!statCatalog.LibrarySupport().ContainsKey("601") && !statCatalog.KnownTitleIds.Contains("601"), "Stat-only title is not supported or discoverable");
            Assert(statCatalog.LastError("602") != null && statCatalog.LastError("603") != null && statCatalog.LastError("605") != null
                && statCatalog.StatData("602") == null && statCatalog.StatData("603") == null && Achievement(statCatalog, "604") == "e", "Malformed stat-only bundles rejected without affecting others");
            Assert(statCatalog.LastError("606") != null && statCatalog.StatData("606") == null && !statCatalog.LibrarySupport().ContainsKey("606"), "An event bundle listed in statsTitles is rejected");
            Assert(statCatalog.LastError("607") != null && statCatalog.StatData("607") == null && statCatalog.LibrarySupport()["607"].CatalogError != null, "A stat-only bundle listed in titles is rejected");
            // An id in both maps rejects the whole manifest (same strictness as any invalid manifest entry).
            var both = Catalog(71, [("604", 70, Bundle("604", 70, "e")), ("601", 71, Bundle("601", 71, "1"))], [("601", 70, StatOnly("601", 70, statStats, Template("601")))]);
            Publish(server, key, both);
            Assert(statCatalog.RefreshAsync(http, true).GetAwaiter().GetResult() == CatalogRefreshOutcome.Rejected && statCatalog.Status.Contains("both") && statCatalog.AcceptedRevision == 70
                && statCatalog.StatData("601") != null, "Id in both titles and statsTitles rejects the manifest and keeps data");
            bool statOnlyBlocked = false; try { statCatalog.PayloadsAsync("601", "1", "0", default).GetAwaiter().GetResult(); } catch (InvalidOperationException) { statOnlyBlocked = true; }
            Assert(statOnlyBlocked, "Stat-only title never produces event payloads");
            Assert(new SignedEventCatalog(statCache, [], pem).StatData("601") != null, "Stat-only title survives restart from the verified cache");
            using (var statClient = new EventCatalogClient(statCatalog, Path.Combine(dir, "statonly-packs")))
            {
                Assert(statClient.CatalogStats("601") != null && statClient.OfficialTitles().All(t => t.TitleId != "601") && statClient.TitleCatalogStatus("601") == null
                    && (statClient.GetCatalogAsync(default).GetAwaiter().GetResult() is var st && !st.TitleIds.Contains("601") && !(st.TestingTitleIds ?? []).Contains("601")), "Client never counts a stat-only title as supported");
                var statPack = new JObject { ["schemaVersion"] = 1, ["titles"] = new JObject { ["601"] = new JObject { ["template"] = Template("601"),
                    ["recipes"] = new JObject { ["recipes"] = new JObject { ["1"] = new JArray { new JArray { new JObject { ["target"] = "REPLACEACH", ["value"] = "packed" } } } } } } } };
                Assert(statClient.ImportEventPackAsync(statPack.ToString(), default).GetAwaiter().GetResult() == 1, "Custom pack imports for a stat-only title");
                Assert(statClient.GetLibrarySupport()["601"].CatalogSource == "custom" && ClientAchievement(statClient, "601") == "packed" && statClient.CatalogStats("601") != null, "Custom pack provides events for a stat-only title; catalog stats still served");
            }
            // Dropping the stat-only title: its tombstone stays stat-only (persisted), including after a restart, so a pack still applies.
            Publish(server, key, Catalog(72, [("604", 70, Bundle("604", 70, "e"))], []));
            RefreshAndLoad(statCatalog, http, server);
            Assert(statCatalog.StatData("601") == null && !statCatalog.LibrarySupport().ContainsKey("601"), "Dropped stat-only title serves no stats and is not an event title");
            using (var restartedClient = new EventCatalogClient(new SignedEventCatalog(statCache, [], pem), Path.Combine(dir, "statonly-packs")))
                Assert(restartedClient.TitleCatalogStatus("601") is { Source: "custom" } && ClientAchievement(restartedClient, "601") == "packed",
                    "After restart, a dropped stat-only title's tombstone does not block its custom pack");

            // End to end through EventCatalogClient: no event data until the signed catalog loads, then catalog-only data.
            var clientRoot = Path.Combine(dir, "client");
            var clientSigned = new SignedEventCatalog(Path.Combine(clientRoot, "signed"), ["345903534"], pem, downloadHttp: http);
            using var client = new EventCatalogClient(clientSigned, Path.Combine(clientRoot, "cache"));
            Assert(client.GetLibrarySupport().Count == 0 && client.OfficialTitles().Length == 0 && client.LocalTitleIds.Length == 0,
                "Client starts with no event data before the signed catalog loads");
            Publish(server, key, Catalog(60, ("502", 40, TwoRequestBundle("502", 40, "c40")), ("503", 20, Bundle("503", 20, "c20")), ("504", 60, Bundle("504", 60, "c60"))));
            var releaseCalls = server.ReleaseCalls;
            var beforeClientRefresh = server.TitleDownloads;
            client.RefreshUpstreamAsync(http, true, default).GetAwaiter().GetResult();
            Assert(server.TitleDownloads == beforeClientRefresh && client.OfficialTitles().Length == 3
                && client.GetLibrarySupport().Count == 3, "A fresh client discovers all official titles from the manifest without downloading bundles");
            using (var cold = new EventCatalogClient(new SignedEventCatalog(Path.Combine(dir, "cold-start"), [], pem, downloadHttp: http), Path.Combine(dir, "cold-packs")))
            {
                var beforeCold = server.TitleDownloads;
                Assert(cold.GetCatalogAsync(default).GetAwaiter().GetResult().TitleIds.Length == 3 && server.TitleDownloads == beforeCold,
                    "First catalog request fetches only the signed manifest");
                Assert(ClientAchievement(cold, "503") == "c20" && server.TitleDownloads == beforeCold + 1,
                    "Sending a selected game's payload fetches only its verified title bundle");
                Assert(cold.GetTitleAsync("503", default).GetAwaiter().GetResult().AchievementIds.SequenceEqual(["1"])
                    && server.TitleDownloads == beforeCold + 1, "Opening the same game reuses the verified cache");
            }
            Assert(server.ReleaseCalls == releaseCalls, "Signed refresh never touches GitHub release assets");
            Assert(client.GetTitleAsync("502", default).GetAwaiter().GetResult().AchievementIds.SequenceEqual(new[] { "1" }), "Title mapping loads");
            Assert(ClientAchievement(client, "502") == "c40" && client.TitleCatalogStatus("502") is { Revision: 40, Source: "catalog" }, "Catalog title served with its revision");
            Assert(ClientAchievement(client, "503") == "c20" && client.TitleCatalogStatus("503") is { Revision: 20, Source: "catalog" }, "Every official title comes from the catalog");
            Assert(ClientAchievement(client, "504") == "c60", "Another official title loads before the feed becomes unavailable");
            Assert(client.TitleCatalogStatus("501") == null, "Unknown title is absent");
            var support = client.GetLibrarySupport();
            Assert(!support.ContainsKey("501") && support["502"].CatalogRevision == 40 && support["504"].Available, "Library uses signed membership");
            Assert(client.OfficialTitles().Select(t => t.TitleId).Order().SequenceEqual(new[] { "502", "503", "504" }), "Discovery includes exactly the published games");
            using (var restartedClient = new EventCatalogClient(new SignedEventCatalog(Path.Combine(clientRoot, "signed"), ["345903534"], pem), Path.Combine(clientRoot, "cache")))
                Assert(ClientAchievement(restartedClient, "502") == "c40", "Verified on-disk cache serves the signed data after restart");

            // Refresh between the two requests of one achievement: the resume checkpoint must restart at request 1.
            var entry = new AchievementLabs.Models.AutoUnlockQueueEntry { AchievementId = "1" };
            var before2 = client.PayloadFingerprint("502", "1");
            Assert(before2 != null && EventCheckpoint.Resume(entry, before2, 2, out _) == 0, "Fresh entry starts at 0");
            EventCheckpoint.Advance(entry, 1, before2);
            var persisted = Newtonsoft.Json.JsonConvert.DeserializeObject<AchievementLabs.Models.AutoUnlockQueueEntry>(Newtonsoft.Json.JsonConvert.SerializeObject(entry))!;
            Assert(persisted.EventRequestIndex == 1 && persisted.EventPayloadFingerprint == before2, "Checkpoint fingerprint survives restart");
            Assert(EventCheckpoint.Resume(persisted, client.PayloadFingerprint("502", "1"), 2, out var noReset) == 1 && noReset == null, "Unchanged recipe resumes at request 2");
            Publish(server, key, Catalog(61, ("502", 61, TwoRequestBundle("502", 61, "c61")), ("503", 20, Bundle("503", 20, "c20")), ("504", 60, Bundle("504", 60, "c60"))));
            client.RefreshUpstreamAsync(http, true, default).GetAwaiter().GetResult();
            client.GetTitleAsync("502", default).GetAwaiter().GetResult();
            var after2 = client.PayloadFingerprint("502", "1");
            Assert(after2 != before2 && EventCheckpoint.Resume(persisted, after2, 2, out var resetReason) == 0 && persisted.EventRequestIndex == 0
                && resetReason != null && resetReason.Contains("changed"), "Changed recipe after a mid-achievement refresh restarts at request 1 and says why");
            Assert(ClientAchievement(client, "502", 0) == "c61" && ClientAchievement(client, "502", 1) == "c61b", "Restarted achievement sends the new recipe's requests");
            var legacyEntry = new AchievementLabs.Models.AutoUnlockQueueEntry { AchievementId = "1", EventRequestIndex = 1 };
            Assert(EventCheckpoint.Resume(legacyEntry, after2, 2, out _) == 1, "Checkpoints saved before fingerprints keep the old resume behaviour");

            // Neither a rejected nor an unreachable signed catalog contacts any other source.
            releaseCalls = server.ReleaseCalls;
            Publish(server, key, Catalog(62, ("502", 61, TwoRequestBundle("502", 61, "c61"))), signatureOverride: new byte[64]);
            client.RefreshUpstreamAsync(http, true, default).GetAwaiter().GetResult();
            Assert(server.ReleaseCalls == releaseCalls && ClientAchievement(client, "502") == "c61", "Rejected signed catalog keeps its verified data");
            server.Offline = true;
            client.RefreshUpstreamAsync(http, true, default).GetAwaiter().GetResult();
            server.Offline = false;
            Assert(server.ReleaseCalls == releaseCalls && client.UpstreamStatus.Contains("unreachable") && ClientAchievement(client, "502") == "c61", "Unreachable signed catalog retains signed data offline");

            // A custom pack overrides an official title and is flagged.
            var pack = new JObject { ["schemaVersion"] = 1, ["titles"] = new JObject { ["504"] = new JObject { ["template"] = Template("504"),
                ["recipes"] = new JObject { ["recipes"] = new JObject { ["1"] = new JArray { new JArray { new JObject { ["target"] = "REPLACEACH", ["value"] = "custom" } } } } } } } };
            Assert(client.ImportEventPackAsync(pack.ToString(), default).GetAwaiter().GetResult() == 1, "Custom pack imported");
            Assert(client.GetLibrarySupport()["504"] is { CustomOverride: false, CatalogSource: "catalog" } && client.TitleCatalogStatus("504") is { OverridesOfficial: false }, "Official catalog wins over an imported pack");
            Assert(ClientAchievement(client, "504") == "c60", "Official title retains its signed mapping");
        }
        finally { Directory.Delete(dir, true); }
        Console.WriteLine("PASS: signed catalog: empty start, stat-only titles, per-title isolation, signature, rollback, sha mismatch, no-op refresh, refresh during queue, unreachable retention, never-cached tombstones, signed cache authority, revision scale, P-256 OID, client end-to-end, checkpoint reset, offline retention, official discovery and custom precedence.");
    }
}
