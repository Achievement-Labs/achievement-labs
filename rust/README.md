# Achievement Labs Native 0.9.7 (Rust)

A native Windows rewrite of Achievement Labs built in Rust with [Slint](https://slint.dev/), designed to dramatically cut startup time, idle/peak memory footprint, and local library/catalog processing latency while maintaining compatibility with the existing Achievement Labs profile and workflows.

## Key Improvements over the Original C# Build

- **Native Rust + Slint UI:** Single self-contained executable (`~38 MB` vs `~123 MB`), eliminating .NET/Avalonia startup and runtime memory overhead (~94% faster startup and ~93–95% lower RAM usage).
- **Scheduled Auto Unlocker (Game Session):** Full parity with the original scheduled auto-unlocker — **Start Auto Unlock** executes queued achievements automatically at the user's configured delays, supports inline delay editing (`minutes`, `HH:MM:SS`, scroll/arrow stepping, and **All** batch apply), multi-game FIFO lineups, and safe pause-on-failure handling.
- **Full Xbox Live Presence Spoofing:** Sends the exact Xbox Live presence heartbeat payload (`expiration: 600`, `id`, `state: "active"`, `sandbox: "RETAIL"`) using Xbox PC App / device-bound `RETAIL` XSTS authorization, with bounded retries, full 4-URI session cleanup on stop, and Start/Pause/Stop integration in Game Session so spoofed gameplay time accrues properly.
- **Silent In-Place Session Renewal (No Hourly Disconnects):** Removes the artificial 1-hour session cutoff and proactively refreshes credentials silently in-place before expiry (~45 min / 10 min before token expiration), keeping long Game Session and spoofing runs connected without interrupting the user.
- **Faster Catalog & Artwork Processing:** Pre-built sorted lookup table for all 10,455 bundled achievement totals (no startup decompression/parsing) and zero-copy fast path for decoded artwork that already matches target dimensions.
- **Auto-Dismissing Toast Notifications & Auth Fixes:** Timed bottom status notifications and resolved account-mismatch / `RETAIL` TitleManaged HTTP 412 unlock auth upgrade paths.

## Benchmarks (Original C# vs. Rust Build)

### Startup and RAM

| Measurement | Original C# | Rust Build (0.9.7) | Reduction |
|---|---:|---:|---:|
| Empty startup | 2,931 ms | **170 ms** | 94.2% |
| Empty idle RAM | 654.60 MiB | **33.18 MiB** | 94.9% |
| 100 games startup | 2,715 ms | **145 ms** | 94.6% |
| 1,000 games startup | 2,574 ms | **146 ms** | 94.3% |
| 10,000 games startup | 3,086 ms | **181 ms** | 94.1% |
| 10,000 games idle RAM | 589.68 MiB | **39.72 MiB** | 93.3% |
| 10,000 games peak RAM | 610.99 MiB | **40.80 MiB** | 93.3% |

### Processing Performance

| Operation | Original C# | Rust Build (0.9.7) |
|---|---:|---:|
| Six library operations, 10,000 games | 48.56 ms | **12.06 ms** |
| Complete catalog processing | 45.21 ms | **17.83 ms** |
| Import 500 achievements | 39.24 ms | **7.51 ms** |
| Exact matching, 256 entries | 28.92 ms | **1.29 ms** |
| Fuzzy matching, 128 entries | 18.43 ms | **1.52 ms** |
| JPEG decoding | 131.02 µs | **82.10 µs** |
| PNG decoding | 269.15 µs | **190.35 µs** |

## Building and Testing (Windows x64 MSVC)

From the `rust/` directory in PowerShell:

```powershell
$env:LOCALAPPDATA = (New-Item -ItemType Directory -Path (Join-Path $env:TEMP ([guid]::NewGuid().ToString('N')))).FullName
cargo test --frozen
cargo build --frozen --release
```

The test profile is scoped to the current PowerShell session. The two online / OS-provider tests remain opt-in (`#[ignore]`). The updater embeds only a public verification key; the matching private signing key is excluded.
