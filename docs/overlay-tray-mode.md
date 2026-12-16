# Windows overlay and tray mode

Press **Alt+U** to open or close the overlay. **Esc** also closes it. The overlay works over borderless and windowed games; Windows cannot place it above an exclusive fullscreen game.

In **Settings → App**, enable **Minimize to the system tray when Alt+U opens the overlay** to hide the main window whenever the overlay opens. Minimizing the window also sends it to the tray. Click the tray icon to restore the window, or right-click it for **Open overlay**, **Open Achievement Labs**, and **Exit Achievement Labs**. The overlay and its core services continue running while the main window is hidden. Catalogue refresh timers pause and Xbox PC app presence polling slows from two to ten seconds, then resume on restore.

The **Show Alt+U hint when a game starts** option controls a short, non-activating banner on the current monitor. It checks the local Steam running-app ID and, when an Xbox session is present, read-only Xbox presence every 20 seconds. It shows once when the detected game changes and remains silent for a game already running when the app starts. An exclusive fullscreen game cannot display the banner.

The app does not sample or log CPU or memory. To compare visible and hidden resource use during a test, run `pwsh -File tools/Measure-OverlayResources.ps1 -DurationSeconds 120` in a separate PowerShell process, then open the CSV it writes. The script samples every five seconds and stops after the requested duration; it has no effect when it is not running. Hiding the window stops its rendering and the catalogue timers, but the .NET runtime may retain allocated memory, so a lower working set is not guaranteed. Compare several visible and hidden samples on the same machine and game.
