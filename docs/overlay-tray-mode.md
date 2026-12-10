# Windows overlay and tray mode

Press **Alt+U** to open or close the overlay. **Esc** also closes it. The overlay works over borderless and windowed games; Windows cannot place it above an exclusive fullscreen game.

In **Settings → App**, enable **Minimize to the system tray when Alt+U opens the overlay** to hide the main window whenever the overlay opens. Minimizing the window also sends it to the tray. Click the tray icon to restore the window, or right-click it for **Open overlay**, **Open Achievement Labs**, and **Exit Achievement Labs**. The overlay and its core services continue running while the main window is hidden. Catalogue refresh timers pause and Xbox PC app presence polling slows from two to ten seconds, then resume on restore.

The **Show Alt+U hint when a game starts** option controls a short, non-activating banner on the current monitor. It checks the local Steam running-app ID and, when an Xbox session is present, read-only Xbox presence every 20 seconds. It shows once when the detected game changes and remains silent for a game already running when the app starts. An exclusive fullscreen game cannot display the banner.

While hidden in tray mode, `overlay-performance.csv` in `%LOCALAPPDATA%\AchievementLabs` records UTC time, phase, process CPU percent, working-set MB, and private MB every 30 seconds. CPU percent is normalized to total machine capacity. The tray menu and tooltip display the latest sample. Hiding the window stops its rendering and the catalogue timers; the .NET runtime may retain allocated memory, so a lower working set is not guaranteed. Compare several visible and hidden samples on the same machine and game.
