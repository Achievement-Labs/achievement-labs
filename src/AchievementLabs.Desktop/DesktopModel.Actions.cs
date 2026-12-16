using System.Collections.ObjectModel;
using Newtonsoft.Json.Linq;
using AchievementLabs.Core;
namespace AchievementLabs.Desktop;
public sealed record ActionReport(string Achievement, string Result);
public sealed partial class DesktopModel
{
    private Dictionary<string, OneCoreAchievementResponse> definitions = [];
    private HashSet<string> mappedIds = [];
    private bool eventCoverageKnown;

    private Achievement[] ApplyEventMappingBadges(Achievement[] rows)
    {
        if (!eventBased || !eventCoverageKnown) return rows.Select(row =>
            row.EventMappingAvailable == null ? row : row with { EventMappingAvailable = null }).ToArray();

        return rows.Select(row => row with { EventMappingAvailable = mappedIds.Contains(row.Id) }).ToArray();
    }
    private bool liveAchievements, eventBased, eventTitleSupported, titleTesting, titlePartial, titleUnderConstruction, unlockAllEnabled;
    private static readonly (HashSet<string> Testing, HashSet<string> ComingSoon, HashSet<string> Partial) localCatalog = LoadLocalCatalog();
    private static (HashSet<string>, HashSet<string>, HashSet<string>) LoadLocalCatalog()
    {
        using var stream = typeof(DesktopModel).Assembly.GetManifestResourceStream("AchievementLabs.PublicCatalog.json");
        if (stream == null) return ([], [], []);
        using var catalog = System.Text.Json.JsonDocument.Parse(stream);
        var rows = catalog.RootElement.EnumerateArray().ToArray();
        return (
            rows.Where(x => x.GetProperty("status").GetString() == "testing").Select(x => x.GetProperty("titleId").GetString()!).ToHashSet(),
            rows.Where(x => x.GetProperty("status").GetString() == "coming-soon").Select(x => x.GetProperty("titleId").GetString()!).ToHashSet(),
            rows.Where(x => x.GetProperty("status").GetString() == "partial").Select(x => x.GetProperty("titleId").GetString()!).ToHashSet()
        );
    }
    private bool titleComingSoon;
    public bool TitleComingSoon => titleComingSoon;
    public bool TitleTesting => titleTesting && !titlePartial && !titleUnderConstruction;
    public bool TitlePartial => titlePartial && !titleUnderConstruction;
    public bool TitleUnderConstruction => titleUnderConstruction;
    public bool TitleNotSupported => eventBased && !eventTitleSupported && !titleComingSoon;
    private string actionSummary = "Load achievements from your account to enable actions.";
    public ObservableCollection<ActionReport> ActionReports { get; } = [];
    public bool UnlockAllEnabled { get => unlockAllEnabled; set { unlockAllEnabled = value; Changed(); NotifyActions(); } }
    public string ActionSummary { get => actionSummary; private set { actionSummary = value; Changed(); } }
    public bool CanUnlockSelected => IsWindows8Page
        ? CanSendWin8 && SelectedAchievement is { } selected && achievements.Contains(selected)
        : AchievementLabs.MultiSelect.BatchPicker.CanUnlockSelected(this);
    public bool CanUnlockAll => CanQuery && liveAchievements && !eventBased && UnlockAllEnabled && SelectedGame != null && !UsesLegacyEndpoint(SelectedGame) && achievements.Any(a => !a.Unlocked);
    private void NotifyActions() { Changed(nameof(TitleComingSoon)); Changed(nameof(TitleTesting)); Changed(nameof(TitlePartial)); Changed(nameof(TitleUnderConstruction)); Changed(nameof(TitleNotSupported)); Changed(nameof(CanUnlockSelected)); Changed(nameof(CanUnlockAll)); }
    private void ResetActions() { ActionReports.Clear(); titleComingSoon = false; titleTesting = false; titlePartial = false; titleUnderConstruction = false; eventBased = false; eventTitleSupported = false; liveAchievements = false; definitions = []; mappedIds = []; eventCoverageKnown = false; ActionSummary = "Load achievements from your account to enable actions."; NotifyActions(); }
    private async Task LoadActionMetadataAsync(AchievementsResponse response, string titleId, int version)
    {
        var nextDefinitions = response.achievements.ToDictionary(a => a.id);
        var nextEventBased = Workflows.AutoUnlockerViewModel.UsesEvents(response.achievements);
        var nextMappedIds = new HashSet<string>();
        string? error = null;
        var nextSupported = false;
        var nextCoverageKnown = false;
        var nextTesting = nextEventBased && localCatalog.Testing.Contains(titleId);
        var nextComingSoon = nextEventBased && localCatalog.ComingSoon.Contains(titleId);
        var nextPartial = nextEventBased && localCatalog.Partial.Contains(titleId);
        var nextUnderConstruction = false;
        if (nextEventBased)
        {
            try
            {
                var catalog = await eventCatalog.GetCatalogAsync(lifetime.Token);
                nextPartial = catalog.PartialTitleIds?.Contains(titleId) == true;
                nextUnderConstruction = catalog.UnderConstructionTitleIds?.Contains(titleId) == true;
                nextTesting = catalog.TestingTitleIds?.Contains(titleId) == true || nextPartial;
                nextSupported = catalog.TitleIds.Contains(titleId) || nextTesting;
                nextComingSoon = catalog.ComingSoonTitleIds?.Contains(titleId) == true;
                if (nextSupported)
                {
                    nextMappedIds = (await eventCatalog.GetTitleAsync(titleId, lifetime.Token)).AchievementIds.ToHashSet();
                }
                else error = nextComingSoon ? "Coming Soon — this title is still being tested." : "This event-based title is not currently supported.";
                nextCoverageKnown = true;
            }
            catch (OperationCanceledException) { throw; }
            catch { error = nextComingSoon ? "Coming Soon — this title is still being tested." : "Event template service unavailable. Try again shortly."; }
        }
        if (version != selectionVersion || lifetime.IsCancellationRequested) return;
        titleComingSoon = nextComingSoon; titleTesting = nextTesting; titlePartial = nextPartial; titleUnderConstruction = nextUnderConstruction; definitions = nextDefinitions; eventBased = nextEventBased; eventTitleSupported = nextSupported; mappedIds = nextMappedIds; eventCoverageKnown = nextCoverageKnown; liveAchievements = true;
        var identifiedMethod = LibrarySupportDiscovery.Classify(JObject.FromObject(response));
        if (identifiedMethod is { } confirmed) RememberLibraryUnlockMethod(titleId, confirmed);
        ActionSummary = error ?? (eventBased ? $"Event-based title · {mappedIds.Count} mapped achievement IDs" : "Title-based achievements · ready for individual actions");
        NotifyActions();
    }    public async Task UnlockSelectedAsync()
    {
        if (!CanUnlockSelected || SelectedAchievement is not { } selected) return;
        if (IsWindows8Page)
        {
            await SendWin8RequestAsync(selected);
            return;
        }
        await SubmitAchievementsAsync([selected.Id]);
    }
    public async Task UnlockAllAsync()
    {
        if (!CanUnlockAll) return;
        await SubmitAchievementsAsync(achievements.Where(a => !a.Unlocked).Select(a => a.Id).ToArray());
    }
    private async Task SubmitAchievementsAsync(string[] ids)
    {
        if(client==null || session==null || SelectedGame==null)return;
        var game=SelectedGame;var source=definitions;var useEvents=eventBased;var version=selectionVersion;
        Busy(true);ActionReports.Clear();ActionSummary="Sending selected achievements together…";
        try {
            await EnsureAuthorizationFreshAsync(lifetime.Token);
            if(useEvents) { try { await EnsureEventTokenAsync(lifetime.Token); } catch(InvalidOperationException error) { if(version==selectionVersion)ActionSummary=error.Message;if(EventTokenRequired!=null)await EventTokenRequired();return; } }
            await requests.WaitAsync(lifetime.Token);
            try {
                var account=session;if(account==null)return;
                async Task<(string Name,string Message,bool Rejected)> Send(string id) {
                    var definition=source[id];using var api=new XboxApiClient(account.Authorization, RegionOverride);
                    MirrorExpectXbox(game.Id,id,definition.name);
                    try {
                        if(session?.Xuid!=account.Xuid)throw new OperationCanceledException();
                        if(useEvents) {
                            var payloads=await eventCatalog.GetPayloadsAsync(game.Id,id,account.Xuid,lifetime.Token);
                            foreach(var payload in payloads.Payloads) {
                                lifetime.Token.ThrowIfCancellationRequested();var result=await api.UnlockEventBasedAchievementWithDiagnostics(account.EventsToken,payload);
                                if(result.StatusCode is 401 or 403) { MirrorCancelXbox(game.Id,id); return(definition.name,"Authorization rejected; refresh the event token.",true); }
                                if(result.StatusCode<200 || result.StatusCode>=300)throw new HttpRequestException($"HTTP {result.StatusCode} {result.ReasonPhrase}");
                            }
                        } else {
                            if(string.IsNullOrWhiteSpace(definition.serviceConfigId) || definition.serviceConfigId==Guid.Empty.ToString())throw new InvalidDataException("Missing service configuration.");
                            await api.UnlockTitleBasedAchievementAsync(definition.serviceConfigId,game.Id,account.Xuid,id,FakeSignature);
                        }
                        if(!await MirrorXboxAppUnlockAsync(game.Id,id,definition.name,lifetime.Token))
                            return(definition.name,"Request accepted · Achievement Mirror couldn't copy it to Steam; see Achievement Mirror",false);
                        return(definition.name,"Request accepted; refresh Xbox progress to verify.",false);
                    } catch(OperationCanceledException) { MirrorCancelXbox(game.Id,id); throw; }
                    catch(Exception error) { MirrorCancelXbox(game.Id,id); return(definition.name,"Request not confirmed · "+error.Message+" · refresh before retrying",false); }
                }
                foreach(var batch in ids.Distinct().Chunk(3)) {
                    var results=await Task.WhenAll(batch.Select(Send));
                    if(version==selectionVersion)foreach(var result in results)ActionReports.Add(new(result.Name,result.Message));
                    if(results.Any(x=>x.Rejected)) { MarkEventTokenRejected();if(EventTokenRequired!=null)await EventTokenRequired();break; }
                }
            } finally { requests.Release(); }
            if(version==selectionVersion)ActionSummary=$"Finished {ActionReports.Count} selected actions. Refresh to verify Xbox progress.";
        } catch(OperationCanceledException) { if(version==selectionVersion)ActionSummary="Stopped. Previously sent requests may have completed; refresh before retrying."; }
        catch(Exception error) { if(version==selectionVersion)ActionSummary=error.Message; }
        finally { Busy(false); }
    }
    private static string SummarizeEventError(string? responseBody)
    {
        if (string.IsNullOrWhiteSpace(responseBody)) return "";
        var singleLine = string.Join(" ", responseBody.Split(['\r', '\n'], StringSplitOptions.RemoveEmptyEntries)).Trim();
        if (singleLine.Length > 240) singleLine = singleLine[..240] + "…";
        return " · " + singleLine;
    }
}

