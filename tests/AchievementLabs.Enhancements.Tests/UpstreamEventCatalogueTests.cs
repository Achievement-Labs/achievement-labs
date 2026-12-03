using AchievementLabs.Core;
using Newtonsoft.Json.Linq;

/// <summary>
/// The custom event pack store (UpstreamEventCatalogue). Official data comes only from the signed catalog, so this
/// store never downloads: there is no release-zip refresh to test, only validated offline pack imports.
/// </summary>
public static class UpstreamEventCatalogueTests
{
    static void Assert(bool value,string message) { if(!value) throw new Exception(message); }
    static string Template(string id)=>new JObject { ["name"]="Microsoft.XboxLive.T"+id+".AchievementUnlock",["data"]=new JObject{["baseData"]=new JObject{["titleId"]=id,["serviceConfigId"]="11111111-2222-3333-4444-555555555555",["name"]="AchievementUnlock",["userId"]="REPLACEXUID",["properties"]=new JObject{["AchievementID"]="REPLACEACH"}}}}.ToString();
    static JObject PackTitle(string id, string value = "1") => new() { ["template"] = Template(id), ["recipes"] = new JObject { ["recipes"] = new JObject { ["1"] = new JArray { new JArray { new JObject { ["target"] = "REPLACEACH", ["value"] = value } } } } } };
    public static void Run()
    {
        var dir=Path.Combine(Path.GetTempPath(),"labs-event-packs-"+Guid.NewGuid().ToString("N"));Directory.CreateDirectory(dir);
        try {
            var path=Path.Combine(dir,"cache.json");
            var catalogue=new UpstreamEventCatalogue(path,new[]{"99","345903534"});
            Assert(catalogue.TitleIds.Length==0 && !File.Exists(path),"A new pack store starts empty and writes nothing");
            Assert(catalogue.GetType().GetMethod("RefreshAsync")==null,"The pack store has no download path (no release-zip source)");
            var pack = new JObject { ["schemaVersion"] = 1, ["titles"] = new JObject { ["105"] = PackTitle("105"), ["99"] = PackTitle("999") } };
            Assert(catalogue.ImportPackAsync(pack.ToString()).GetAwaiter().GetResult() == 1, "Offline pack adds new titles and preserves reserved editions");
            Assert(catalogue.SkippedEntries.Any(entry => entry.TitleId == "99" && entry.Reason.Contains("Protected")), "Protected entries are reported");
            var payload=catalogue.PayloadsAsync("105","1","0",default).GetAwaiter().GetResult();
            Assert(JObject.Parse(payload.Payloads[0])["data"]!["baseData"]!["properties"]!["AchievementID"]!.ToString()=="1","Imported ordinary replacement builds offline");
            Assert(new UpstreamEventCatalogue(path, new[]{"99"}).Contains("105"), "Offline imported titles survive restart");
            Assert(catalogue.ImportPackAsync(pack.ToString()).GetAwaiter().GetResult() == 0, "Repeated pack import is idempotent");
            var beforeImport = File.ReadAllText(path);
            pack["titles"]!["106"] = PackTitle("999");
            bool rejected = false;
            try { catalogue.ImportPackAsync(pack.ToString()).GetAwaiter().GetResult(); } catch(InvalidDataException) { rejected = true; }
            Assert(rejected && File.ReadAllText(path) == beforeImport && !catalogue.Contains("106"), "Bad pack identity leaves memory and disk unchanged");
            Assert(JObject.Parse(beforeImport)["data"]!.Children<JProperty>().Last().Name == "SupportedTitleIDs", "Pack import preserves catalogue ordering");
            var v2 = new JObject { ["schemaVersion"] = 2, ["titles"] = new JObject { ["105"] = new JObject { ["template"] = "", ["recipes"] = new JObject { ["recipes"] = new JObject() },
                ["status"] = new JObject { ["classification"] = "Unsupported", ["count"] = 0, ["reason"] = "Withdrawn" } } } };
            Assert(catalogue.ImportPackAsync(v2.ToString()).GetAwaiter().GetResult() == 1 && !catalogue.Contains("105") && catalogue.KnownTitleIds.Contains("105"), "Disabled pack record withdraws a title");
            Assert(!new UpstreamEventCatalogue(path, []).LibrarySupport()["105"].Available, "Disabled pack record survives restart");
            File.WriteAllText(path,"broken");Assert(new UpstreamEventCatalogue(path,new[]{"99"}).TitleIds.Length==0,"Corrupt cache fails closed");
        } finally {Directory.Delete(dir,true);}
        Console.WriteLine("PASS: custom event packs: validation, reserved mappings, restart, idempotence, rollback, ordering, disabled records and corrupt cache. No downloads.");
    }
}
