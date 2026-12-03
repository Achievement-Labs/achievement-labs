static class RepoPaths
{
    /// <summary>The repository's author-maintained src/AchievementLabs.App/Events folder, found by walking up from the build output.</summary>
    public static string AppEvents
    {
        get
        {
            for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir != null; dir = dir.Parent)
            {
                var candidate = Path.Combine(dir.FullName, "src", "AchievementLabs.App", "Events");
                if (File.Exists(Path.Combine(candidate, "index.json"))) return candidate;
            }
            throw new DirectoryNotFoundException("Could not find src/AchievementLabs.App/Events above " + AppContext.BaseDirectory);
        }
    }
}
