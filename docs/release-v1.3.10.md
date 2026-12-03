# Achievement Labs v1.3.10

- Fixed official event titles failing to load after the event catalog moved out of the app. The app now loads the signed catalog index first, then downloads and verifies the selected game's recipes when they are needed.
- Library support and game discovery appear as soon as the signed index is available, without waiting for every title bundle to download.
- Missing cached recipes are fetched again, including when the catalog index has not changed. Previously verified recipes remain available during a temporary download failure.
- The stats editor also fetches the selected title's signed stat recipes on demand. Imported packs continue to work for titles outside the official catalog.
